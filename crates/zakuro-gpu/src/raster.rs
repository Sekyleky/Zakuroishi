use std::collections::{HashMap, VecDeque};
use std::mem::MaybeUninit;
use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use rayon::prelude::*;
use wide::{f32x4, i32x4};

use crate::registers::*;
use crate::lighting::{Lighting, Tables};

#[cfg(feature = "vulkan")]
pub(crate) mod hardware;
#[cfg(test)]
mod vertex_tests;
use crate::texture::TextureFormat;
use crate::upscale::TextureUpscale;
use crate::shader::{self, ShaderUnit, Vec4};
use crate::{format::ColorFormat, GpuMemory};

pub(crate) fn read_float24(registers: &[u32], index: usize) -> f32 {
    crate::shader::isa::decode_float24(registers[index])
}

fn loc_register(registers: &[u32], index: usize) -> u32 {
    (registers[index] & 0x0FFF_FFFF) << 3
}

struct AttributeLoader {
    offset: u32,
    components: u64,
    stride: u32,
    component_count: u32,
}

fn read_loaders(registers: &[u32]) -> [AttributeLoader; REG_ATTRIBUTE_LOADER_COUNT] {
    std::array::from_fn(|i| {
        let base = REG_ATTRIBUTE_LOADER + i * REG_ATTRIBUTE_LOADER_STRIDE;
        let word1 = registers[base + 1];
        let word2 = registers[base + 2];
        AttributeLoader {
            offset: registers[base] & 0x0FFF_FFFF,
            components: word1 as u64 | (((word2 & 0xFFFF) as u64) << 32),
            stride: (word2 >> 16) & 0xFF,
            component_count: (word2 >> 28) & 0xF,
        }
    })
}

fn attribute_format(registers: &[u32], slot: u32) -> (u32, u32) {
    let combined =
        registers[REG_ATTRIBUTE_FORMAT_LOW] as u64 | ((registers[REG_ATTRIBUTE_FORMAT_HIGH] as u64) << 32);
    let nibble = ((combined >> (slot * 4)) & 0xF) as u32;
    (nibble & 0x3, (nibble >> 2) + 1)
}

fn component_size(ty: u32) -> u32 {
    match ty {
        0 | 1 => 1,
        2 => 2,
        _ => 4,
    }
}

#[cfg(any(test, feature = "vulkan"))]
fn component(bytes: &[u8], ty: u32) -> f32 {
    match ty {
        0 => bytes[0] as i8 as f32,
        1 => bytes[0] as f32,
        2 => i16::from_le_bytes([bytes[0], bytes[1]]) as f32,
        _ => f32::from_bits(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
    }
}

struct Field {
    id: usize,
    offset: u32,
    ty: u32,
    count: u32,
}

struct LoaderLayout {
    index: usize,
    offset: u32,
    stride: u32,
    size: u32,
    fields: Vec<Field>,
}

struct VertexLayout {
    loaders: Vec<LoaderLayout>,
}

impl VertexLayout {
    fn read(registers: &[u32]) -> VertexLayout {
        let loaders = read_loaders(registers)
            .iter()
            .enumerate()
            .filter(|(_, loader)| loader.component_count > 0)
            .map(|(index, loader)| {
                let mut offset = 0u32;
                let mut fields = Vec::new();
                for slot in 0..loader.component_count.min(12) {
                    let id = ((loader.components >> (slot * 4)) & 0xF) as usize;
                    if id >= 12 {
                        offset = offset.next_multiple_of(4) + (id as u32 - 11) * 4;
                        continue;
                    }
                    let (ty, count) = attribute_format(registers, id as u32);
                    let size = component_size(ty);
                    offset = offset.next_multiple_of(size);
                    fields.push(Field { id, offset, ty, count });
                    offset += size * count;
                }
                LoaderLayout { index, offset: loader.offset, stride: loader.stride, size: offset, fields }
            })
            .collect();
        VertexLayout { loaders }
    }
}

#[derive(Clone)]
struct InputPlan {
    template: [Vec4; shader::INPUT_REGISTERS],
    fixed: [Option<usize>; shader::INPUT_REGISTERS],
    loaders: Vec<LoaderPlan>,
}

#[derive(Clone)]
struct LoaderPlan {
    index: usize,
    offset: u32,
    stride: u32,
    size: u32,
    reach: usize,
    fields: Vec<PlacedField>,
}

#[derive(Clone)]
struct PlacedField {
    offset: u32,
    ty: u32,
    count: u32,
    register: usize,
}

impl InputPlan {
    fn new(registers: &[u32], layout: &VertexLayout, fixed: &[Vec4; 16]) -> InputPlan {
        let mut source = [None; 12];
        for (l, loader) in layout.loaders.iter().enumerate() {
            for (f, field) in loader.fields.iter().enumerate() {
                source[field.id] = Some((l, f));
            }
        }
        let count = (((registers[REG_VS_NUM_INPUT_ATTRIBUTES] & 0xF) + 1) as usize).min(12);
        let map = registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] as u64
            | ((registers[REG_VS_BLOCK + SHADER_INPUT_MAP_HIGH] as u64) << 32);
        let mut owner = [None; shader::INPUT_REGISTERS];
        for id in 0..count {
            owner[((map >> (id * 4)) & 0xF) as usize] = Some(id);
        }
        let fixed_mask = (registers[REG_ATTRIBUTE_FORMAT_HIGH] >> 16) & 0xFFF;
        let mut template = [shader::ZERO; shader::INPUT_REGISTERS];
        let mut fixed_registers = [None; shader::INPUT_REGISTERS];
        let mut loaders: Vec<LoaderPlan> = layout
            .loaders
            .iter()
            .map(|loader| LoaderPlan {
                index: loader.index,
                offset: loader.offset,
                stride: loader.stride,
                size: loader.size,
                reach: 0,
                fields: Vec::new(),
            })
            .collect();
        for (register, id) in owner.iter().enumerate() {
            let Some(id) = *id else { continue };
            match source[id] {
                Some((l, f)) => {
                    let field = &layout.loaders[l].fields[f];
                    loaders[l].reach = loaders[l].reach.max(field.offset as usize + FIELD_READ);
                    loaders[l].fields.push(PlacedField { offset: field.offset, ty: field.ty, count: field.count, register });
                }
                None if fixed_mask & (1 << id) != 0 => fixed_registers[register] = Some(id),
                None => template[register] = [0.0, 0.0, 0.0, 1.0],
            }
        }
        loaders.retain(|loader| !loader.fields.is_empty());
        let mut plan = InputPlan { template, fixed: fixed_registers, loaders };
        plan.refresh(registers, fixed);
        plan
    }

    fn refresh(&mut self, registers: &[u32], fixed: &[Vec4; 16]) {
        for loader in &mut self.loaders {
            loader.offset = registers[REG_ATTRIBUTE_LOADER + loader.index * REG_ATTRIBUTE_LOADER_STRIDE] & 0x0FFF_FFFF;
        }
        for (register, id) in self.fixed.iter().enumerate() {
            if let Some(id) = *id {
                self.template[register] = fixed[id];
            }
        }
    }

    fn fetch_all<M: GpuMemory>(&self, memory: &mut M, base: u32, vertices: &[u32], inputs: &mut Vec<[Vec4; shader::INPUT_REGISTERS]>) {
        inputs.clear();
        inputs.resize(vertices.len(), self.template);
        let (Some(&low), Some(&high)) = (vertices.iter().min(), vertices.iter().max()) else {
            return;
        };
        for loader in &self.loaders {
            let size = loader.size as usize;
            let (first, last) = (base + loader.offset + low * loader.stride, base + loader.offset + high * loader.stride);
            let start = memory.translate(first);
            let along = memory.translate(last) == start.wrapping_add(last - first);
            if let Some(bytes) = along.then(|| memory.slice(start, (last - first) as usize + size)).flatten() {
                loader.place_all(bytes, low, vertices, inputs);
                continue;
            }
            for (input, &vertex) in inputs.iter_mut().zip(vertices) {
                let vertex = memory.translate(base + loader.offset + vertex * loader.stride);
                match memory.slice(vertex, size) {
                    Some(bytes) => loader.place(bytes, input),
                    None => {
                        let mut bytes = [0u8; 256];
                        memory.read(vertex, &mut bytes[..size]);
                        loader.place(&bytes[..size], input);
                    }
                }
            }
        }
    }

    fn copy<M: GpuMemory>(&self, memory: &mut M, base: u32, (low, high): (u32, u32), count: u32) -> Option<Vec<Vec<u8>>> {
        let size = |loader: &LoaderPlan| ((high - low) * loader.stride + loader.size) as usize;
        let mut arrays = COPIES.take(self.loaders.iter().map(size).max().unwrap_or(0));
        arrays.resize_with(self.loaders.len(), Vec::new);
        for (loader, array) in self.loaders.iter().zip(&mut arrays) {
            let size = loader.size as usize;
            let (first, last) = (base + loader.offset + low * loader.stride, base + loader.offset + high * loader.stride);
            let len = (last - first) as usize + size;
            if len > (count as usize * loader.stride.max(loader.size) as usize).saturating_mul(4) + 4096 {
                return None;
            }
            let start = memory.translate(first);
            if memory.translate(last) != start.wrapping_add(last - first) {
                return None;
            }
            make_room(array, len);
            array.clear();
            array.extend_from_slice(memory.slice(start, len)?);
        }
        Some(arrays)
    }

    fn decode(&self, arrays: &[Vec<u8>], low: u32, vertices: &[u32], inputs: &mut Vec<[Vec4; shader::INPUT_REGISTERS]>) {
        inputs.clear();
        inputs.resize(vertices.len(), self.template);
        for (loader, bytes) in self.loaders.iter().zip(arrays) {
            loader.place_all(bytes, low, vertices, inputs);
        }
    }

    #[cfg(test)]
    fn fetch<M: GpuMemory>(&self, memory: &mut M, base: u32, vertex_index: u32) -> [Vec4; shader::INPUT_REGISTERS] {
        let mut inputs = Vec::new();
        self.fetch_all(memory, base, &[vertex_index], &mut inputs);
        inputs[0]
    }
}

const FIELD_READ: usize = 16;

fn padded(bytes: &[u8], at: usize) -> [u8; FIELD_READ] {
    let mut read = [0; FIELD_READ];
    let bytes = &bytes[at..];
    let there = bytes.len().min(FIELD_READ);
    read[..there].copy_from_slice(&bytes[..there]);
    read
}

#[inline(always)]
fn field_rows(read: impl Fn(usize) -> [u8; FIELD_READ], at: [usize; shader::QUAD], ty: u32, count: u32, rows: &mut [[f32; shader::QUAD]; 4]) {
    let words = |word: usize| i32x4::new(at.map(|at| i32::from_le_bytes(read(at).as_chunks::<4>().0[word])));
    let mut put = |values: [f32x4; 4]| {
        for (row, values) in rows.iter_mut().zip(values) {
            *row = values.to_array();
        }
    };
    let float = i32x4::round_float;
    match ty {
        0 => {
            let words = words(0);
            put([float(words << 24 >> 24), float(words << 16 >> 24), float(words << 8 >> 24), float(words >> 24)]);
        }
        1 => {
            let (words, byte) = (words(0), i32x4::splat(0xFF));
            put([float(words & byte), float(words >> 8 & byte), float(words >> 16 & byte), float(words >> 24 & byte)]);
        }
        2 => {
            let (first, second) = (words(0), words(1));
            put([float(first << 16 >> 16), float(first >> 16), float(second << 16 >> 16), float(second >> 16)]);
        }
        _ => {
            let vertex = |at: usize| f32x4::new(std::array::from_fn(|word| f32::from_le_bytes(read(at).as_chunks::<4>().0[word])));
            put(f32x4::transpose(at.map(vertex)));
        }
    }
    for (component, (row, value)) in rows.iter_mut().zip([0.0, 0.0, 0.0, 1.0]).enumerate() {
        if component >= count as usize {
            *row = [value; shader::QUAD];
        }
    }
}

impl LoaderPlan {
    #[inline(always)]
    fn rows(&self, bytes: impl Fn(usize) -> [u8; FIELD_READ], at: [usize; shader::QUAD], read: u16, rows: &mut shader::Rows) {
        for field in self.fields.iter().filter(|field| read & 1 << field.register != 0) {
            field_rows(&bytes, at.map(|at| at + field.offset as usize), field.ty, field.count, &mut rows[field.register]);
        }
    }

    #[cold]
    #[inline(never)]
    fn last_rows(&self, bytes: &[u8], at: [usize; shader::QUAD], read: u16, rows: &mut shader::Rows) {
        self.rows(|at| padded(bytes, at), at, read, rows);
    }

    fn place_all(&self, bytes: &[u8], low: u32, vertices: &[u32], inputs: &mut [[Vec4; shader::INPUT_REGISTERS]]) {
        let size = self.size as usize;
        for (input, &vertex) in inputs.iter_mut().zip(vertices) {
            let at = ((vertex - low) * self.stride) as usize;
            self.place(&bytes[at..at + size], input);
        }
    }

    fn place(&self, bytes: &[u8], input: &mut [Vec4; shader::INPUT_REGISTERS]) {
        for field in &self.fields {
            let (at, count) = (field.offset as usize, field.count as usize);
            let mut value = [0.0f32, 0.0, 0.0, 1.0];
            let slots = value.iter_mut().enumerate().take(count);
            match field.ty {
                0 => slots.for_each(|(i, slot)| *slot = bytes[at + i] as i8 as f32),
                1 => slots.for_each(|(i, slot)| *slot = bytes[at + i] as f32),
                2 => slots.for_each(|(i, slot)| *slot = i16::from_le_bytes([bytes[at + i * 2], bytes[at + i * 2 + 1]]) as f32),
                _ => slots.for_each(|(i, slot)| {
                    let word = &bytes[at + i * 4..at + i * 4 + 4];
                    *slot = f32::from_bits(u32::from_le_bytes([word[0], word[1], word[2], word[3]]));
                }),
            }
            input[field.register] = value;
        }
    }
}

const PLAN_KEY: usize = 2 + REG_ATTRIBUTE_LOADER_COUNT * 2 + 3;
const PLANS: usize = 32;

#[derive(Default)]
struct Plans {
    keys: Vec<[u32; PLAN_KEY]>,
    plans: Vec<InputPlan>,
    current: usize,
    next: usize,
}

impl Plans {
    fn update(&mut self, registers: &[u32], fixed: &[Vec4; 16]) -> &InputPlan {
        let mut key = [0; PLAN_KEY];
        key[0] = registers[REG_ATTRIBUTE_FORMAT_LOW];
        key[1] = registers[REG_ATTRIBUTE_FORMAT_HIGH];
        for i in 0..REG_ATTRIBUTE_LOADER_COUNT {
            let base = REG_ATTRIBUTE_LOADER + i * REG_ATTRIBUTE_LOADER_STRIDE;
            key[2 + i * 2] = registers[base + 1];
            key[3 + i * 2] = registers[base + 2];
        }
        key[PLAN_KEY - 3] = registers[REG_VS_NUM_INPUT_ATTRIBUTES];
        key[PLAN_KEY - 2] = registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW];
        key[PLAN_KEY - 1] = registers[REG_VS_BLOCK + SHADER_INPUT_MAP_HIGH];
        let found = if self.keys.get(self.current) == Some(&key) {
            Some(self.current)
        } else {
            self.keys.iter().position(|kept| *kept == key)
        };
        self.current = match found {
            Some(i) => {
                self.plans[i].refresh(registers, fixed);
                i
            }
            None => {
                let plan = InputPlan::new(registers, &VertexLayout::read(registers), fixed);
                if self.keys.len() < PLANS {
                    self.keys.push(key);
                    self.plans.push(plan);
                    self.keys.len() - 1
                } else {
                    let i = self.next;
                    self.next = (i + 1) % PLANS;
                    self.keys[i] = key;
                    self.plans[i] = plan;
                    i
                }
            }
        };
        &self.plans[self.current]
    }

    fn current(&self) -> &InputPlan {
        &self.plans[self.current]
    }
}

#[cfg(test)]
fn fetch_vertex<M: GpuMemory>(
    registers: &[u32],
    memory: &mut M,
    base: u32,
    layout: &VertexLayout,
    fixed: &[Vec4; 16],
    vertex_index: u32,
) -> [Vec4; shader::INPUT_REGISTERS] {
    InputPlan::new(registers, layout, fixed).fetch(memory, base, vertex_index)
}

fn map_inputs(registers: &[u32], block: usize, attributes: &[Vec4]) -> [Vec4; shader::INPUT_REGISTERS] {
    let map = registers[block + SHADER_INPUT_MAP_LOW] as u64
        | ((registers[block + SHADER_INPUT_MAP_HIGH] as u64) << 32);
    let mut input = [shader::ZERO; shader::INPUT_REGISTERS];
    for (id, value) in attributes.iter().enumerate() {
        let register = ((map >> (id * 4)) & 0xF) as usize;
        input[register] = *value;
    }
    input
}

#[derive(Clone, Copy)]
struct Vertex {
    clip: Vec4,
    color: Vec4,
    texcoords: [[f32; 2]; 3],
    quaternion: Vec4,
    view: [f32; 3],
    texcoord0_w: f32,
}

impl Vertex {
    fn new(values: [f32; VALUES]) -> Vertex {
        let v = values;
        Vertex {
            clip: [v[0], v[1], v[2], v[3]],
            color: [v[4], v[5], v[6], v[7]],
            texcoords: [[v[8], v[9]], [v[10], v[11]], [v[12], v[13]]],
            quaternion: [v[14], v[15], v[16], v[17]],
            view: [v[18], v[19], v[20]],
            texcoord0_w: v[21],
        }
    }

    fn values(&self) -> [f32; VALUES] {
        let ([x, y, z, w], [r, g, b, a], [i, j, k, l]) = (self.clip, self.color, self.quaternion);
        let ([[u0, v0], [u1, v1], [u2, v2]], [vx, vy, vz]) = (self.texcoords, self.view);
        [x, y, z, w, r, g, b, a, u0, v0, u1, v1, u2, v2, i, j, k, l, vx, vy, vz, self.texcoord0_w]
    }

    fn lerp(&self, other: &Vertex, t: f32) -> Vertex {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Vertex {
            clip: std::array::from_fn(|i| mix(self.clip[i], other.clip[i])),
            color: std::array::from_fn(|i| mix(self.color[i], other.color[i])),
            texcoords: std::array::from_fn(|set| {
                std::array::from_fn(|i| mix(self.texcoords[set][i], other.texcoords[set][i]))
            }),
            quaternion: std::array::from_fn(|i| mix(self.quaternion[i], other.quaternion[i])),
            view: std::array::from_fn(|i| mix(self.view[i], other.view[i])),
            texcoord0_w: mix(self.texcoord0_w, other.texcoord0_w),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct OutputMap {
    position: [(usize, usize); 4],
    color: [Option<(usize, usize)>; 4],
    texcoords: [[Option<(usize, usize)>; 2]; 3],
    quaternion: [Option<(usize, usize)>; 4],
    view: [Option<(usize, usize)>; 3],
    texcoord0_w: Option<(usize, usize)>,
}

impl Default for OutputMap {
    fn default() -> Self {
        OutputMap {
            position: [(0, 0), (0, 1), (0, 2), (0, 3)],
            color: [
                Some((2, 0)),
                Some((2, 1)),
                Some((2, 2)),
                Some((2, 3)),
            ],
            texcoords: [[Some((3, 0)), Some((3, 1))], [None; 2], [None; 2]],
            quaternion: [None; 4],
            view: [None; 3],
            texcoord0_w: None,
        }
    }
}

fn read_output_map(registers: &[u32]) -> OutputMap {
    let total = (registers[REG_SHADER_OUTPUT_TOTAL] & 0x7).min(7) as usize;
    if total == 0 {
        return OutputMap::default();
    }

    let mut map = OutputMap {
        position: [(0, 0), (0, 1), (0, 2), (0, 3)],
        color: [None; 4],
        texcoords: [[None; 2]; 3],
        quaternion: [None; 4],
        view: [None; 3],
        texcoord0_w: None,
    };
    let mut saw_position = false;

    for register in 0..total {
        let word = registers[REG_SHADER_OUTPUT_MAP + register];
        for component in 0..4 {
            let semantic = ((word >> (component * 8)) & 0x1F) as usize;
            let slot = (register, component);
            match semantic {
                0..=3 => {
                    map.position[semantic] = slot;
                    saw_position = true;
                }
                4..=7 => map.quaternion[semantic - 4] = Some(slot),
                8..=11 => map.color[semantic - 8] = Some(slot),
                12..=13 => map.texcoords[0][semantic - 12] = Some(slot),
                14..=15 => map.texcoords[1][semantic - 14] = Some(slot),
                16 => map.texcoord0_w = Some(slot),
                18..=20 => map.view[semantic - 18] = Some(slot),
                22..=23 => map.texcoords[2][semantic - 22] = Some(slot),
                _ => {}
            }
        }
    }

    if !saw_position {
        return OutputMap::default();
    }
    map
}

fn pack_outputs(outputs: &[Vec4; shader::OUTPUT_REGISTERS], mask: u32) -> [Vec4; 16] {
    if mask & 0xFFFF == 0 {
        return *outputs;
    }
    let mut packed = [shader::ZERO; 16];
    let enabled = (0..shader::OUTPUT_REGISTERS).filter(|register| mask & (1 << register) != 0);
    for (slot, register) in enabled.enumerate() {
        packed[slot] = outputs[register];
    }
    packed
}

const VALUES: usize = 22;

#[derive(Clone, Copy)]
struct VertexPlan {
    from: [u8; VALUES],
}

const PLAN_ZERO: u8 = 64;
const PLAN_ONE: u8 = 65;

impl VertexPlan {
    fn new(map: &OutputMap, mask: u32) -> VertexPlan {
        let mut registers = [None; shader::OUTPUT_REGISTERS];
        let enabled = (0..shader::OUTPUT_REGISTERS).filter(|register| mask & 0xFFFF == 0 || mask & (1 << register) != 0);
        for (slot, register) in enabled.enumerate() {
            registers[slot] = Some(register);
        }
        let read = |(attribute, component): (usize, usize)| registers[attribute].map_or(PLAN_ZERO, |register| (register * 4 + component) as u8);
        let or = |slot: Option<(usize, usize)>, missing: u8| slot.map_or(missing, read);
        let mut from = [PLAN_ZERO; VALUES];
        for i in 0..4 {
            from[i] = read(map.position[i]);
            from[4 + i] = or(map.color[i], PLAN_ONE);
            from[14 + i] = or(map.quaternion[i], PLAN_ZERO);
        }
        for (set, coordinates) in map.texcoords.iter().enumerate() {
            for (i, &slot) in coordinates.iter().enumerate() {
                from[8 + set * 2 + i] = or(slot, PLAN_ZERO);
            }
        }
        for (i, &slot) in map.view.iter().enumerate() {
            from[18 + i] = or(slot, PLAN_ZERO);
        }
        from[21] = or(map.texcoord0_w, PLAN_ONE);
        VertexPlan { from }
    }

    fn vertex(&self, outputs: &[Vec4; shader::OUTPUT_REGISTERS]) -> Vertex {
        let outputs = outputs.as_flattened();
        Vertex::new(self.from.map(|from| match from {
            PLAN_ZERO => 0.0,
            PLAN_ONE => 1.0,
            from => outputs[from as usize],
        }))
    }

    #[inline(always)]
    fn quad(&self, outputs: &shader::Rows, quad: &mut Quad) {
        const MISSING: [[f32; shader::QUAD]; 2] = [[0.0; shader::QUAD], [1.0; shader::QUAD]];
        let outputs: &[[f32; shader::QUAD]; PLAN_ZERO as usize] = outputs.as_flattened().try_into().expect("four rows a register");
        for (row, from) in quad.iter_mut().zip(self.from) {
            let from = from as usize;
            let written = &outputs[from % outputs.len()];
            let missing = &MISSING[from % MISSING.len()];
            *row = *if from < outputs.len() { written } else { missing };
        }
    }
}

type Quad = [[f32; shader::QUAD]; VALUES];

#[derive(Default)]
struct Shaded {
    quads: Vec<Quad>,
    count: usize,
}

impl Shaded {
    fn vertex(&self, i: usize) -> Vertex {
        let quad = &self.quads[i / shader::QUAD];
        Vertex::new(std::array::from_fn(|value| quad[value][i % shader::QUAD]))
    }
}

impl FromIterator<Vertex> for Shaded {
    fn from_iter<I: IntoIterator<Item = Vertex>>(vertices: I) -> Shaded {
        let mut shaded = Shaded::default();
        for vertex in vertices {
            let lane = shaded.count % shader::QUAD;
            if lane == 0 {
                shaded.quads.push([[0.0; shader::QUAD]; VALUES]);
            }
            let quad = shaded.quads.last_mut().expect("just made");
            for (row, value) in quad.iter_mut().zip(vertex.values()) {
                row[lane] = value;
            }
            shaded.count += 1;
        }
        shaded
    }
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Inputs(&'a [[Vec4; shader::INPUT_REGISTERS]]),
    Arrays(&'a Arrays, &'a [u32]),
}

impl Source<'_> {
    fn len(&self) -> usize {
        match self {
            Source::Inputs(inputs) => inputs.len(),
            Source::Arrays(_, vertices) => vertices.len(),
        }
    }

    fn start(&self) -> &[Vec4; shader::INPUT_REGISTERS] {
        match self {
            Source::Inputs(_) => &[shader::ZERO; shader::INPUT_REGISTERS],
            Source::Arrays(arrays, _) => &arrays.plan.template,
        }
    }

    #[inline]
    fn load(&self, first: usize, read: u16, rows: &mut shader::Rows) {
        let (arrays, vertices) = match self {
            Source::Inputs(inputs) => return shader::to_rows(read, &inputs[first..], rows),
            Source::Arrays(arrays, vertices) => (arrays, vertices),
        };
        let vertices: [u32; shader::QUAD] = std::array::from_fn(|lane| vertices[(first + lane).min(vertices.len() - 1)]);
        for (loader, bytes) in arrays.plan.loaders.iter().zip(&arrays.arrays) {
            let at = vertices.map(|vertex| ((vertex - arrays.low) * loader.stride) as usize);
            let last = at[0].max(at[1]).max(at[2]).max(at[3]);
            if last + loader.reach > bytes.len() {
                loader.last_rows(bytes, at, read, rows);
                continue;
            }
            // SAFETY: `reach` covers FIELD_READ bytes from every field's offset, and `last` is the furthest vertex.
            loader.rows(|at| unsafe { bytes.as_ptr().add(at).cast::<[u8; FIELD_READ]>().read() }, at, read, rows);
        }
    }

    fn inputs(&self) -> std::borrow::Cow<'_, [[Vec4; shader::INPUT_REGISTERS]]> {
        match self {
            Source::Inputs(inputs) => (*inputs).into(),
            Source::Arrays(arrays, vertices) => {
                let mut inputs = Vec::new();
                arrays.plan.decode(&arrays.arrays, arrays.low, vertices, &mut inputs);
                inputs.into()
            }
        }
    }
}

fn process_vertices<'a>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    source: Source,
    order: Option<&'a [u32]>,
    split: usize,
    shaded: &mut Shaded,
) -> Option<&'a [u32]> {
    let _timed = crate::timed(2);
    if log::log_enabled!(log::Level::Trace) {
        if let Some(input) = source.inputs().first() {
            let used_uniforms = vertex_shader.float_uniforms.iter().filter(|u| **u != shader::ZERO).count();
            log::trace!(
                "vertex shader: entry {}, {used_uniforms} non-zero uniforms, output mask 0x{:X}, \
                 first vertex inputs {:?}",
                vertex_shader.entry_point,
                registers[REG_VS_OUTPUT_MASK],
                &input[..8],
            );
        }
    }
    let map = read_output_map(registers);
    if registers[REG_GEOSTAGE_CONFIG] & 0x3 == 2 {
        let outputs = shade(registers, vertex_shader, &source.inputs(), split);
        let outputs: Box<dyn Iterator<Item = [Vec4; 16]>> = match order {
            Some(order) => Box::new(order.iter().map(|&i| outputs[i as usize])),
            None => Box::new(outputs.iter().copied()),
        };
        *shaded = geometry_stage(registers, geometry_shader, &map, outputs, split).into_iter().collect();
        return None;
    }
    let plan = VertexPlan::new(&map, registers[REG_VS_OUTPUT_MASK]);
    shaded.count = source.len();
    let count = shaded.count.div_ceil(shader::QUAD);
    if shaded.quads.len() < count {
        shaded.quads = vec![[[0.0; shader::QUAD]; VALUES]; count.next_power_of_two()];
    }
    let quads = &mut shaded.quads[..count];
    let shade = |from: usize, quads: &mut [Quad]| {
        let count = (quads.len() * shader::QUAD).min(source.len() - from);
        shader::run_quads(
            vertex_shader,
            source.start(),
            count,
            |first, read, rows| source.load(from + first, read, rows),
            |first, _, rows| plan.quad(rows, &mut quads[first / shader::QUAD]),
        );
    };
    if shaded.count < split {
        shade(0, quads);
    } else {
        let chunk = parallel_chunk(shaded.count);
        quads.par_chunks_mut(chunk / shader::QUAD).enumerate().for_each(|(i, quads)| shade(i * chunk, quads));
    }
    order
}

#[derive(Clone, Copy)]
enum Vertices<'a> {
    Unshaded {
        vertex_shader: &'a ShaderUnit,
        geometry_shader: &'a ShaderUnit,
        inputs: &'a [[Vec4; shader::INPUT_REGISTERS]],
        order: Option<&'a [u32]>,
    },
    #[cfg(feature = "vulkan")]
    Raw {
        vertex_shader: &'a ShaderUnit,
        raw: &'a hardware::RawInputs,
        order: hardware::RawOrder<'a>,
    },
    Shaded(&'a Shaded),
    Prepared(&'a Lent),
}

impl Vertices<'_> {
    fn len(&self) -> usize {
        match self {
            Vertices::Unshaded { inputs, order, .. } => order.map_or(inputs.len(), <[u32]>::len),
            #[cfg(feature = "vulkan")]
            Vertices::Raw { order, .. } => order.len(),
            Vertices::Shaded(shaded) => shaded.count,
            Vertices::Prepared(prepared) => prepared.order().map_or(prepared.shaded.count, <[u32]>::len),
        }
    }
}

#[derive(Default)]
struct Prepared {
    shaded: Shaded,
    order: Vec<u32>,
    named: Option<Arc<Named>>,
    ordered: bool,
    vertices: Vec<u32>,
    placement: Placement,
    placing: Placing,
}

impl Prepared {
    fn order(&self) -> Option<&[u32]> {
        self.ordered.then(|| self.named.as_ref().map_or(&self.order[..], |named| &named.names().1))
    }

    fn size(&self) -> usize {
        let vertices = self.shaded.quads.capacity() * size_of::<Quad>() + self.placement.placed.capacity() * size_of::<Screen>();
        vertices + (self.order.capacity() + self.vertices.capacity() + self.placement.indices.capacity()) * 4 + self.placing.slots.capacity() * size_of::<Slot>()
    }
}

struct Spare<T> {
    kept: Mutex<([Vec<T>; SIZES], usize)>,
    most: usize,
    size: fn(&T) -> usize,
    holds: fn(&T) -> usize,
}

const SIZES: usize = 18;

impl<T: Default> Spare<T> {
    const fn new(most: usize, size: fn(&T) -> usize, holds: fn(&T) -> usize) -> Spare<T> {
        Spare { kept: Mutex::new(([const { Vec::new() }; SIZES], 0)), most, size, holds }
    }

    fn take(&self, count: usize) -> T {
        let least = (count.next_power_of_two().ilog2() as usize).min(SIZES - 1);
        let mut kept = self.kept.lock().unwrap();
        let (kept, total) = &mut *kept;
        let (smaller, enough) = kept.split_at_mut(least);
        let buffers = enough.iter_mut().chain(smaller.iter_mut().rev()).find_map(Vec::pop).unwrap_or_default();
        *total -= (self.size)(&buffers);
        buffers
    }

    fn give(&self, buffers: T) {
        let size = (self.size)(&buffers);
        let Some(most) = (self.holds)(&buffers).checked_ilog2() else { return };
        let mut kept = self.kept.lock().unwrap();
        if kept.1 + size <= self.most {
            kept.1 += size;
            kept.0[(most as usize).min(SIZES - 1)].push(buffers);
        }
    }
}

fn make_room<T>(buffer: &mut Vec<T>, count: usize) {
    if buffer.capacity() < count {
        *buffer = Vec::with_capacity(count.next_power_of_two());
    }
}

static SPARE: Spare<Prepared> = Spare::new(24 << 20, Prepared::size, |prepared| prepared.shaded.quads.len() * shader::QUAD);
static COPIES: Spare<Vec<Vec<u8>>> = Spare::new(8 << 20, |arrays| arrays.iter().map(Vec::capacity).sum(), |arrays| arrays.iter().map(Vec::capacity).max().unwrap_or(0));

struct Lent(Prepared);

impl Drop for Lent {
    fn drop(&mut self) {
        self.0.named = None;
        SPARE.give(std::mem::take(&mut self.0));
    }
}

impl std::ops::Deref for Lent {
    type Target = Prepared;

    fn deref(&self) -> &Prepared {
        &self.0
    }
}

impl std::ops::DerefMut for Lent {
    fn deref_mut(&mut self) -> &mut Prepared {
        &mut self.0
    }
}

#[derive(Default)]
struct Placement {
    placed: Vec<Screen>,
    indices: Vec<u32>,
    triangles: usize,
    clipped_away: u32,
    culled: u32,
}

struct Seen {
    registers: Box<[u32]>,
    vertex_shader: ShaderUnit,
    geometry_shader: Option<ShaderUnit>,
    fixed_attributes: [Vec4; 16],
    view: Option<View>,
}

pub struct Handed {
    seen: Arc<Seen>,
    writes: Option<u64>,
    job: Arc<Job>,
}

struct Job {
    state: Mutex<Work>,
    done: Condvar,
}

enum Work {
    Waiting(Fetched),
    Running,
    Done(Option<Lent>),
    Gone,
}

impl Job {
    fn run(&self, seen: &Seen) -> bool {
        let mut state = self.state.lock().unwrap();
        if !matches!(*state, Work::Waiting(_)) {
            return false;
        }
        let Work::Waiting(fetched) = std::mem::replace(&mut *state, Work::Running) else {
            unreachable!("work that was waiting")
        };
        drop(state);
        let prepared = prepare(seen, fetched);
        *self.state.lock().unwrap() = Work::Done(prepared);
        self.done.notify_all();
        true
    }
}

impl Handed {
    fn new(seen: Arc<Seen>, writes: Option<u64>, fetched: Fetched) -> Handed {
        let job = Arc::new(Job { state: Mutex::new(Work::Waiting(fetched)), done: Condvar::new() });
        Handed { seen, writes, job }
    }

    pub(crate) fn start(ahead: &VecDeque<Option<Handed>>) {
        let jobs: Vec<_> = ahead.iter().flatten().map(|handed| (handed.seen.clone(), handed.job.clone())).collect();
        if jobs.len() > 1 {
            rayon::spawn_broadcast(move |_| jobs.iter().for_each(|(seen, job)| _ = job.run(seen)));
        }
    }

    fn take(self, ahead: &VecDeque<Option<Handed>>) -> Option<Option<Lent>> {
        let mut ahead = ahead.iter().flatten();
        let mut state = self.job.state.lock().unwrap();
        loop {
            match std::mem::replace(&mut *state, Work::Gone) {
                Work::Waiting(fetched) => {
                    drop(state);
                    return Some(prepare(&self.seen, fetched));
                }
                Work::Running => {
                    *state = Work::Running;
                    drop(state);
                    let helped = ahead.any(|next| next.job.run(&next.seen));
                    state = self.job.state.lock().unwrap();
                    if !helped && matches!(*state, Work::Running) {
                        state = self.job.done.wait(state).unwrap();
                    }
                }
                Work::Done(prepared) => return Some(prepared),
                Work::Gone => return None,
            }
        }
    }
}

impl Drop for Handed {
    fn drop(&mut self) {
        if let Ok(mut state) = self.job.state.lock() {
            if matches!(*state, Work::Waiting(_)) {
                *state = Work::Gone;
            }
        }
    }
}

impl Handed {
    fn holds(
        &self,
        registers: &[u32],
        vertex_shader: &ShaderUnit,
        geometry_shader: &ShaderUnit,
        fixed_attributes: &[Vec4; 16],
        writes: Option<u64>,
    ) -> bool {
        let seen = &*self.seen;
        writes.is_some()
            && writes == self.writes
            && *seen.registers == *registers
            && same_bits(&seen.fixed_attributes, fixed_attributes)
            && seen.vertex_shader.runs_like(vertex_shader)
            && seen.geometry_shader.as_ref().is_none_or(|unit| unit.runs_like(geometry_shader))
    }
}

pub(crate) fn same_bits(a: &[Vec4], b: &[Vec4]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits))
}

#[cfg(feature = "vulkan")]
fn shading_ahead() -> bool {
    if let Some(options) = crate::backend::renderer_options() {
        return options.shade_ahead;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("ZAKURO_SHADE_AHEAD").map_or(true, |value| value != "0"))
}

pub(crate) fn hand_out<M: GpuMemory>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    fixed_attributes: &[Vec4; 16],
    memory: &mut M,
    resources: &mut Resources,
    indexed: bool,
) -> Option<Handed> {
    let vertex_count = registers[REG_VERTEX_COUNT];
    if vertex_count < HAND_OUT_FROM || vertex_count > 0x1_0000 {
        return None;
    }
    let writes = memory.writes();
    let scratch = resources.scratch.get_or_insert_with(Box::default);
    read_indices(registers, memory, scratch, indexed);
    let plan = scratch.plans.update(registers, fixed_attributes);
    let named = indexed.then(|| scratch.named.get(registers, &scratch.bytes));
    let range = named.as_ref().map_or_else(
        || {
            let first = registers[REG_VERTEX_OFFSET];
            (first, first + vertex_count - 1)
        },
        |named| named.range,
    );
    let attribute_base = loc_register(registers, REG_ATTRIBUTE_BASE);
    let fetched = match plan.copy(memory, attribute_base, range, vertex_count) {
        Some(arrays) => Fetched::Arrays(Box::new(Arrays {
            plan: plan.clone(),
            indices: named,
            first: registers[REG_VERTEX_OFFSET],
            count: vertex_count,
            low: range.0,
            arrays,
        })),
        None => {
            fetch(registers, memory, scratch, indexed);
            Fetched::Inputs(std::mem::take(&mut scratch.inputs), indexed.then(|| scratch.order.clone()))
        }
    };
    let seen = Arc::new(Seen {
        registers: registers.into(),
        vertex_shader: vertex_shader.for_draw(),
        geometry_shader: (registers[REG_GEOSTAGE_CONFIG] & 0x3 == 2).then(|| geometry_shader.for_draw()),
        fixed_attributes: *fixed_attributes,
        view: resources.view,
    });
    Some(Handed::new(seen, writes, fetched))
}

enum Fetched {
    Inputs(Vec<[Vec4; shader::INPUT_REGISTERS]>, Option<Vec<u32>>),
    Arrays(Box<Arrays>),
}

#[cfg_attr(test, derive(Clone))]
struct Arrays {
    plan: InputPlan,
    indices: Option<Arc<Named>>,
    first: u32,
    count: u32,
    low: u32,
    arrays: Vec<Vec<u8>>,
}

struct Named {
    bytes: Vec<u8>,
    short: bool,
    range: (u32, u32),
    names: OnceLock<(Vec<u32>, Vec<u32>)>,
}

impl Named {
    fn new(bytes: Vec<u8>, short: bool) -> Named {
        let range = match short {
            true => {
                let halves = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b) as u32);
                halves.fold((u32::MAX, 0), |(low, high), index| (low.min(index), high.max(index)))
            }
            false => bytes.iter().fold((u32::MAX, 0), |(low, high), &index| (low.min(index as u32), high.max(index as u32))),
        };
        Named { bytes, short, range, names: OnceLock::new() }
    }

    fn names(&self) -> &(Vec<u32>, Vec<u32>) {
        thread_local! {
            static NAMES: std::cell::RefCell<Names> = std::cell::RefCell::default();
        }
        if let Some(names) = self.names.get() {
            return names;
        }
        let (mut unique, mut order) = (Vec::new(), Vec::new());
        NAMES.with_borrow_mut(|names| match self.short {
            true => names.unique(self.bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b) as u32), &mut unique, &mut order),
            false => names.unique(self.bytes.iter().map(|&b| b as u32), &mut unique, &mut order),
        });
        _ = self.names.set((unique, order));
        self.names.get().expect("just set, here or on another thread")
    }
}

const KEPT_INDEX_BYTES: usize = 1 << 20;

#[derive(Default)]
struct KeptNames {
    kept: HashMap<(u32, u32, usize), Arc<Named>>,
    size: usize,
}

impl KeptNames {
    fn get(&mut self, registers: &[u32], bytes: &[u8]) -> Arc<Named> {
        let index_array = registers[REG_INDEX_ARRAY];
        let key = (registers[REG_ATTRIBUTE_BASE], index_array, bytes.len());
        if let Some(named) = self.kept.get(&key).filter(|named| named.bytes == bytes) {
            return named.clone();
        }
        if self.size + bytes.len() > KEPT_INDEX_BYTES {
            self.kept.clear();
            self.size = 0;
        }
        let named = Arc::new(Named::new(bytes.to_vec(), index_array & 0x8000_0000 != 0));
        if self.kept.insert(key, named.clone()).is_none() {
            self.size += bytes.len();
        }
        named
    }
}

const HAND_OUT_FROM: u32 = 64;

fn prepare(seen: &Seen, fetched: Fetched) -> Option<Lent> {
    static OFF: std::sync::OnceLock<ShaderUnit> = std::sync::OnceLock::new();
    let registers = &seen.registers[..];
    let viewport = viewport(registers)?;
    let geometry_shader = seen.geometry_shader.as_ref().unwrap_or_else(|| OFF.get_or_init(ShaderUnit::new));
    let count = match &fetched {
        Fetched::Inputs(inputs, _) => inputs.len(),
        Fetched::Arrays(arrays) => arrays.indices.as_ref().map_or(arrays.count as usize, |named| named.names().0.len()),
    };
    let mut lent = Lent(SPARE.take(count));
    let Prepared { shaded, order, named, ordered, vertices, placement, placing } = &mut *lent;
    let (source, given) = match &fetched {
        Fetched::Inputs(inputs, given) => {
            order.clear();
            order.extend(given.iter().flatten());
            (Source::Inputs(inputs), given.is_some().then_some(&order[..]))
        }
        Fetched::Arrays(arrays) => match &arrays.indices {
            Some(indices) => {
                let (vertices, order) = named.insert(indices.clone()).names();
                (Source::Arrays(arrays, vertices), Some(&order[..]))
            }
            None => {
                vertices.clear();
                vertices.extend(arrays.first..arrays.first + arrays.count);
                (Source::Arrays(arrays, vertices), None)
            }
        },
    };
    let given = process_vertices(registers, &seen.vertex_shader, geometry_shader, source, given, HANDED_SPLIT, shaded);
    place(registers, shaded, given, viewport, seen.view, placement, placing);
    *ordered = given.is_some();
    if let Fetched::Arrays(arrays) = fetched {
        COPIES.give(arrays.arrays);
    }
    Some(lent)
}

static NARROW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);

static ZOOM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);

static LATE_SCREENS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_late_screens(on: bool) {
    LATE_SCREENS.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn late_screens() -> bool {
    LATE_SCREENS.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_wide(top_width: f32) {
    let narrow = if top_width.is_finite() && top_width > 400.0 { 400.0 / top_width } else { 1.0 };
    NARROW.store(narrow.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

pub fn set_field_of_view(percent: i32) {
    ZOOM.store((100.0 / percent.clamp(80, 130) as f32).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

pub fn set_ambient_occlusion(samples: u32, strength: u32) {
    #[cfg(feature = "vulkan")]
    hardware::occlusion::set_ambient_occlusion(samples, strength);
    #[cfg(not(feature = "vulkan"))]
    let _ = (samples, strength);
}

pub type View = (f32, f32);

pub fn view() -> View {
    let read = |factor: &std::sync::atomic::AtomicU32| f32::from_bits(factor.load(std::sync::atomic::Ordering::Relaxed));
    (read(&NARROW), read(&ZOOM))
}

fn narrows(registers: &[u32], viewport: (f32, f32, f32, f32), kept: Option<View>) -> Option<(f32, f32)> {
    let (narrow, zoom) = kept.unwrap_or_else(view);
    narrows_by(narrow, zoom, registers, viewport)
}

fn narrows_by(narrow: f32, zoom: f32, registers: &[u32], (_, _, width, height): (f32, f32, f32, f32)) -> Option<(f32, f32)> {
    let depth = registers[REG_DEPTH_COLOR_MASK];
    if (narrow, zoom) == (1.0, 1.0) || depth & 1 == 0 || depth >> 4 & 7 == 1 {
        return None;
    }
    let shaped = |long: f32, short: f32| [(1.0, 1.0), (2.0, 1.0), (1.0, 2.0)].iter().any(|(l, s)| (long / l * 3.0 - short / s * 5.0).abs() < 1.0);
    match (shaped(height, width), shaped(width, height)) {
        (true, _) => Some((zoom, narrow * zoom)),
        (_, true) => Some((narrow * zoom, zoom)),
        _ => None,
    }
}

fn viewport(registers: &[u32]) -> Option<(f32, f32, f32, f32)> {
    let signed10 = |value: u32| (((value & 0x3FF) << 22) as i32 >> 22) as f32;
    let viewport_x = signed10(registers[REG_VIEWPORT_XY]);
    let viewport_y = signed10(registers[REG_VIEWPORT_XY] >> 16);
    let viewport_width = read_float24(registers, REG_VIEWPORT_WIDTH) * 2.0;
    let viewport_height = read_float24(registers, REG_VIEWPORT_HEIGHT) * 2.0;
    if viewport_width <= 0.0 || viewport_height <= 0.0 {
        return None;
    }
    Some((viewport_x, viewport_y, viewport_width, viewport_height))
}

#[derive(Default)]
struct Placing {
    slots: Vec<Slot>,
    polygon: Vec<Vertex>,
    spare: Vec<Vertex>,
    screen: Vec<Screen>,
}

fn place(
    registers: &[u32],
    shaded: &Shaded,
    order: Option<&[u32]>,
    viewport: (f32, f32, f32, f32),
    kept: Option<View>,
    placement: &mut Placement,
    placing: &mut Placing,
) {
    let Placement { placed, indices, .. } = placement;
    let Placing { slots, polygon, spare, screen } = placing;
    let narrow = narrows(registers, viewport, kept);
    let flip = upside_down(registers).then(|| buffer_size(registers, viewport).1 as f32);
    let to_window = |vertex: &Vertex| {
        to_screen(vertex, viewport).map(|screen| match flip {
            Some(height) => Screen { y: height - screen.y, ..screen },
            None => screen,
        })
    };

    placed.clear();
    slots.clear();
    make_room(placed, shaded.count + shader::QUAD);
    make_room(slots, shaded.count + shader::QUAD);
    for (i, quad) in shaded.quads[..shaded.count.div_ceil(shader::QUAD)].iter().enumerate() {
        let first = placed.len();
        let screens = placed.spare_capacity_mut().first_chunk_mut().expect("room for a quad more");
        let (inside, x, y) = place_quad(quad, narrow, viewport, flip, screens);
        let there = shaded.count - i * shader::QUAD;
        if inside == 0b1111 && there >= shader::QUAD {
            slots.extend_from_slice(&[0, 1, 2, 3].map(|lane| ((first + lane) as u32, x[lane], y[lane])));
            // SAFETY: a quad with a vertex inside is written whole.
            unsafe { placed.set_len(first + shader::QUAD) };
            continue;
        }
        let mut kept = 0;
        for lane in 0..there.min(shader::QUAD) {
            if inside & 1 << lane == 0 {
                slots.push((OUTSIDE, 0.0, 0.0));
                continue;
            }
            slots.push(((first + kept) as u32, x[lane], y[lane]));
            screens[kept] = screens[lane];
            kept += 1;
        }
        // SAFETY: a quad with a vertex inside is written whole.
        unsafe { placed.set_len(first + kept) };
    }

    let topology = (registers[REG_PRIMITIVE_CONFIG] >> 8) & 0x3;
    let cull_mode = registers[REG_FACE_CULLING] & 0x3;
    let cull = (cull_mode != 0).then_some((cull_mode == 1) != flip.is_some());
    let count = order.map_or(shaded.count, <[u32]>::len);
    let triangles = if topology == 1 || topology == 2 { count.saturating_sub(2) } else { count / 3 };
    let mut clipped_away = 0u32;
    let mut clip = |corners: [u32; 3], indices: &mut Vec<u32>, mut written: usize| {
        let corners = corners.map(|i| {
            let mut vertex = shaded.vertex(i as usize);
            if let Some((x, y)) = narrow.filter(|_| vertex.clip[3] != 1.0) {
                vertex.clip[0] *= x;
                vertex.clip[1] *= y;
            }
            vertex
        });
        clip_triangle(corners, polygon, spare);
        screen.clear();
        screen.extend(polygon.iter().filter_map(to_window));
        if screen.len() < 3 || screen.len() != polygon.len() {
            clipped_away += 1;
            return written;
        }
        let at = |i: usize| (0, screen[i].x, screen[i].y);
        if cull == Some(counter_clockwise(at(0), at(1), at(2))) {
            return written;
        }
        let first = placed.len() as u32;
        placed.extend_from_slice(screen);
        indices.resize(indices.len() + (screen.len() - 3) * 3, 0);
        for i in 1..screen.len() as u32 - 1 {
            indices[written..written + 3].copy_from_slice(&[first, first + i, first + i + 1]);
            written += 3;
        }
        written
    };
    let strip = |t: usize| [t + t % 2, t + 1 - t % 2, t + 2];
    let fan = |t: usize| [0, t + 1, t + 2];
    let list = |t: usize| [t * 3, t * 3 + 1, t * 3 + 2];
    let drawn = match (topology, order) {
        (1, Some(order)) => face(triangles, |t| strip(t).map(|i| order[i]), slots, cull, indices, &mut clip),
        (1, None) => face(triangles, |t| strip(t).map(|i| i as u32), slots, cull, indices, &mut clip),
        (2, Some(order)) => face(triangles, |t| fan(t).map(|i| order[i]), slots, cull, indices, &mut clip),
        (2, None) => face(triangles, |t| fan(t).map(|i| i as u32), slots, cull, indices, &mut clip),
        (_, Some(order)) => face(triangles, |t| list(t).map(|i| order[i]), slots, cull, indices, &mut clip),
        (_, None) => face(triangles, |t| list(t).map(|i| i as u32), slots, cull, indices, &mut clip),
    };
    let culled = (triangles - drawn) as u32 - clipped_away;
    (placement.triangles, placement.clipped_away, placement.culled) = (triangles, clipped_away, culled);
}

const OUTSIDE: u32 = u32::MAX;

type Slot = (u32, f32, f32);

#[inline(always)]
fn counter_clockwise(p: Slot, q: Slot, r: Slot) -> bool {
    (q.1 - p.1) * (r.2 - p.2) - (q.2 - p.2) * (r.1 - p.1) > 0.0
}

#[inline(always)]
fn face(
    triangles: usize,
    corners: impl Fn(usize) -> [u32; 3],
    slots: &[Slot],
    cull: Option<bool>,
    indices: &mut Vec<u32>,
    clip: &mut dyn FnMut([u32; 3], &mut Vec<u32>, usize) -> usize,
) -> usize {
    make_room(indices, triangles * 3);
    indices.resize(triangles * 3, 0);
    let (mut next, mut written, mut drawn) = (0, 0, 0);
    while next < triangles {
        let first = written;
        let out = &mut indices[..];
        while next < triangles {
            let [a, b, c] = corners(next).map(|i| slots[i as usize]);
            if a.0.max(b.0).max(c.0) == OUTSIDE {
                break;
            }
            out[written..written + 3].copy_from_slice(&[a.0, b.0, c.0]);
            written += if cull == Some(counter_clockwise(a, b, c)) { 0 } else { 3 };
            next += 1;
        }
        drawn += (written - first) / 3;
        if next < triangles {
            let before = written;
            written = clip(corners(next), indices, written);
            drawn += (written > before) as usize;
            next += 1;
        }
    }
    indices.truncate(written);
    drawn
}

#[inline]
fn place_quad(
    quad: &Quad,
    narrow: Option<(f32, f32)>,
    viewport: (f32, f32, f32, f32),
    flip: Option<f32>,
    screens: &mut [MaybeUninit<Screen>; shader::QUAD],
) -> (u32, [f32; shader::QUAD], [f32; shader::QUAD]) {
    let (vx, vy, vw, vh) = viewport;
    let (one, half) = (f32x4::splat(1.0), f32x4::splat(0.5));
    let mut rows = quad.map(f32x4::new);
    let [mut x, mut y, z, w, ..] = rows;
    if let Some((across, along)) = narrow {
        let flat = w.simd_eq(one);
        x = flat.select(x, x * f32x4::splat(across));
        y = flat.select(y, y * f32x4::splat(along));
    }
    let zero = f32x4::splat(0.0);
    let inside = (w - f32x4::splat(1e-5)).simd_ge(zero) & z.simd_le(zero) & (z + w).simd_ge(zero);
    let inside = inside.to_bitmask();
    if inside == 0 {
        return (0, [0.0; shader::QUAD], [0.0; shader::QUAD]);
    }
    let inv_w = one / w;
    let snap = |c: f32x4| f32x4::new((c * f32x4::splat(16.0)).to_array().map(f32::round)) / f32x4::splat(16.0);
    for row in &mut rows[4..] {
        *row *= inv_w;
    }
    rows[0] = snap(f32x4::splat(vx) + (x * inv_w * half + half) * f32x4::splat(vw));
    rows[1] = snap(f32x4::splat(vy) + (y * inv_w * half + half) * f32x4::splat(vh));
    if let Some(height) = flip {
        rows[1] = f32x4::splat(height) - rows[1];
    }
    rows[2] = z * inv_w;
    rows[3] = inv_w;
    let (blocks, rest) = rows.as_chunks::<4>();
    let mut screens = screens.each_mut().map(screen_values);
    for (i, block) in blocks.iter().enumerate() {
        for (screen, values) in screens.iter_mut().zip(f32x4::transpose(*block)) {
            screen[i * 4..i * 4 + 4].write_copy_of_slice(&values.to_array());
        }
    }
    let &[a, b] = rest else { unreachable!("two values more") };
    for (screen, values) in screens.iter_mut().zip(f32x4::transpose([a, b, zero, zero])) {
        screen[VALUES - 2..].write_copy_of_slice(&values.to_array()[..2]);
    }
    (inside, rows[0].to_array(), rows[1].to_array())
}

fn projected(registers: &[u32]) -> bool {
    (registers[TEXTURE_UNIT_BASES[0] + 2] >> 28) & 7 == 3
}

pub(super) fn upside_down(registers: &[u32]) -> bool {
    registers[REG_FRAMEBUFFER_DIMENSIONS] & (1 << 24) == 0
}

fn buffer_size(registers: &[u32], (x, y, width, height): (f32, f32, f32, f32)) -> (u32, u32) {
    let dimensions = registers[REG_FRAMEBUFFER_DIMENSIONS];
    let right = (x + width).round() as i32;
    let top = (y + height).round() as i32;
    ((dimensions & 0x7FF).max(right.max(1) as u32), (((dimensions >> 12) & 0x3FF) + 1).max(top.max(1) as u32))
}

#[cfg(feature = "vulkan")]
fn output_semantics(registers: &[u32]) -> [u32; 24] {
    let map = read_output_map(registers);
    let mask = registers[REG_VS_OUTPUT_MASK] & 0xFFFF;
    let mut enabled = [0; shader::OUTPUT_REGISTERS];
    let mut count = 0;
    for register in (0..shader::OUTPUT_REGISTERS).filter(|r| mask == 0 || mask & (1 << r) != 0) {
        enabled[count] = register;
        count += 1;
    }
    let enabled = &enabled[..count];
    let slot = |slot: Option<(usize, usize)>| match slot {
        None => hardware::MISSING,
        Some((attribute, component)) => {
            enabled.get(attribute).map_or(hardware::ZERO, |&register| (register * 4 + component) as u32)
        }
    };
    let [t0, t1, t2] = map.texcoords;
    let slots = map
        .position
        .map(Some)
        .into_iter()
        .chain(map.color)
        .chain(t0)
        .chain(t1)
        .chain(t2)
        .chain(map.quaternion)
        .chain(map.view)
        .chain([map.texcoord0_w]);
    let mut semantics = [hardware::MISSING; 24];
    for (semantic, found) in semantics.iter_mut().zip(slots) {
        *semantic = slot(found);
    }
    semantics
}

pub(crate) fn placing_outputs(registers: &[u32]) -> (u16, u16) {
    let map = read_output_map(registers);
    let mask = registers[REG_VS_OUTPUT_MASK] & 0xFFFF;
    let register = |attribute: usize| (0..shader::OUTPUT_REGISTERS).filter(|r| mask == 0 || mask & (1 << r) != 0).nth(attribute);
    let outputs = |slots: &mut dyn Iterator<Item = (usize, usize)>| {
        slots.filter_map(|(attribute, _)| register(attribute)).fold(0, |outputs, register| outputs | 1 << register)
    };
    let placing = outputs(&mut map.position.into_iter().chain(map.quaternion.into_iter().flatten()).chain(map.view.into_iter().flatten()));
    let coordinates = outputs(&mut map.texcoords.into_iter().flatten().flatten());
    (placing, coordinates)
}

#[cfg(feature = "vulkan")]
#[derive(Default)]
struct LastSemantics {
    read: [u32; 9],
    semantics: Option<[u32; 24]>,
}

#[cfg(feature = "vulkan")]
impl LastSemantics {
    fn get(&mut self, registers: &[u32]) -> [u32; 24] {
        let mut read = [0; 9];
        read[0] = registers[REG_SHADER_OUTPUT_TOTAL];
        read[1..8].copy_from_slice(&registers[REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END]);
        read[8] = registers[REG_VS_OUTPUT_MASK];
        match self.semantics {
            Some(semantics) if self.read == read => semantics,
            _ => {
                let semantics = output_semantics(registers);
                *self = LastSemantics { read, semantics: Some(semantics) };
                semantics
            }
        }
    }
}

const PARALLEL_VERTICES: usize = 512;
const HANDED_SPLIT: usize = 8192;
const PARALLEL_CHUNK: usize = 64;

fn parallel_chunk(count: usize) -> usize {
    (count / (rayon::current_num_threads() * 4)).next_multiple_of(8).max(PARALLEL_CHUNK)
}

fn shade(registers: &[u32], unit: &ShaderUnit, inputs: &[[Vec4; shader::INPUT_REGISTERS]], split: usize) -> Vec<[Vec4; 16]> {
    let mask = registers[REG_VS_OUTPUT_MASK];
    let packed = |inputs| shader::run_vertices(unit, inputs).into_iter().map(|outputs| pack_outputs(&outputs, mask));
    if inputs.len() < split {
        return packed(inputs).collect();
    }
    inputs.par_chunks(parallel_chunk(inputs.len())).flat_map_iter(packed).collect()
}

fn geometry_stage(
    registers: &[u32],
    unit: &ShaderUnit,
    map: &OutputMap,
    vertex_outputs: impl Iterator<Item = [Vec4; 16]>,
    split: usize,
) -> Vec<Vertex> {
    let mode = registers[REG_GS_CONFIG] & 0xFF;
    if mode == 2 {
        return fixed_geometry(registers, unit, map, vertex_outputs);
    }
    if mode != 0 {
        log::warn!("geometry shader mode {mode} is not implemented");
        return Vec::new();
    }
    let per_vertex = ((registers[REG_VS_OUTPUT_TOTAL] & 0xF) + 1) as usize;
    let per_invocation = ((registers[REG_GS_BLOCK + SHADER_INPUT_CONFIG] & 0xF) + 1) as usize;
    let output_mask = registers[REG_GS_BLOCK + SHADER_OUTPUT_MASK];

    let mut pending: Vec<Vec4> = Vec::with_capacity(16);
    let mut invocations = Vec::new();
    for outputs in vertex_outputs {
        pending.extend_from_slice(&outputs[..per_vertex]);
        if pending.len() < per_invocation {
            continue;
        }
        invocations.push(map_inputs(registers, REG_GS_BLOCK, &pending[..per_invocation]));
        pending.clear();
    }
    let emitted: Vec<Vec<_>> = if invocations.len() < split / 4 {
        shader::run_geometry_many(unit, &invocations)
    } else {
        invocations.par_chunks(PARALLEL_CHUNK / 4).flat_map_iter(|chunk| shader::run_geometry_many(unit, chunk)).collect()
    };

    let plan = VertexPlan::new(map, output_mask);
    let mut vertices = Vec::new();
    for (input, triangles) in invocations.iter().zip(&emitted) {
        if vertices.is_empty() && log::log_enabled!(log::Level::Trace) {
            let used_uniforms = unit.float_uniforms.iter().filter(|u| **u != shader::ZERO).count();
            log::trace!(
                "geometry shader: entry {} com mode 0x{:X}, {per_vertex} per vertex, \
                 {per_invocation} per invocation, input map 0x{:08X}, output mask 0x{:X}, \
                 {used_uniforms} non-zero uniforms, bools 0x{:X}, ints {:?}, inputs {:?}, \
                 first output {:?}, {} triangles",
                unit.entry_point,
                registers[REG_VS_COM_MODE],
                registers[REG_GS_BLOCK + SHADER_INPUT_MAP_LOW],
                output_mask,
                unit.bool_uniforms,
                unit.int_uniforms,
                &input[..per_invocation.min(4)],
                triangles.first().map(|t| &t[0][..4]),
                triangles.len(),
            );
        }
        for triangle in triangles {
            for outputs in triangle {
                vertices.push(plan.vertex(outputs));
            }
        }
    }
    vertices
}

fn fixed_geometry(registers: &[u32], unit: &ShaderUnit, map: &OutputMap, vertex_outputs: impl Iterator<Item = [Vec4; 16]>) -> Vec<Vertex> {
    let config = registers[REG_GS_CONFIG];
    let per_vertex = ((registers[REG_VS_OUTPUT_TOTAL] & 0xF) + 1) as usize;
    let start = (config >> 16 & 0xFF) as usize;
    let end = start + per_vertex * ((config >> 8 & 0xF) + 1) as usize;
    let plan = VertexPlan::new(map, registers[REG_GS_BLOCK + SHADER_OUTPUT_MASK]);
    let mut unit = unit.clone();
    let mut at = start;
    let mut vertices = Vec::new();
    for outputs in vertex_outputs {
        for &value in &outputs[..per_vertex] {
            if let Some(uniform) = unit.float_uniforms.get_mut(at) {
                *uniform = value;
            }
            at += 1;
        }
        if at >= end {
            at = start;
            for triangle in shader::run_geometry_many(&unit, &[[shader::ZERO; shader::INPUT_REGISTERS]]).into_iter().flatten() {
                vertices.extend(triangle.iter().map(|outputs| plan.vertex(outputs)));
            }
        }
    }
    vertices
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
struct Screen {
    x: f32,
    y: f32,
    z: f32,
    inv_w: f32,
    color_over_w: Vec4,
    texcoords_over_w: [[f32; 2]; 3],
    quaternion_over_w: Vec4,
    view_over_w: [f32; 3],
    texcoord0_w_over_w: f32,
}

#[inline(always)]
fn screen_values(screen: &mut MaybeUninit<Screen>) -> &mut [MaybeUninit<f32>; VALUES] {
    const { assert!(size_of::<Screen>() == VALUES * size_of::<f32>()) };
    // SAFETY: a Screen is VALUES floats in a row, as the assertion above and `repr(C)` hold.
    unsafe { &mut *std::ptr::from_mut(screen).cast() }
}

fn to_screen(vertex: &Vertex, viewport: (f32, f32, f32, f32)) -> Option<Screen> {
    let (vx, vy, vw, vh) = viewport;
    let w = vertex.clip[3];
    if w.abs() < 1e-8 {
        return None;
    }
    let inv_w = 1.0 / w;
    let ndc_x = vertex.clip[0] * inv_w;
    let ndc_y = vertex.clip[1] * inv_w;

    let snap = |c: f32| (c * 16.0).round() / 16.0;
    Some(Screen {
        x: snap(vx + (ndc_x * 0.5 + 0.5) * vw),
        y: snap(vy + (ndc_y * 0.5 + 0.5) * vh),
        z: vertex.clip[2] * inv_w,
        inv_w,
        color_over_w: vertex.color.map(|c| c * inv_w),
        texcoords_over_w: vertex.texcoords.map(|[u, v]| [u * inv_w, v * inv_w]),
        quaternion_over_w: vertex.quaternion.map(|c| c * inv_w),
        view_over_w: vertex.view.map(|c| c * inv_w),
        texcoord0_w_over_w: vertex.texcoord0_w * inv_w,
    })
}

const CLIP_PLANES: [fn(&Vertex) -> f32; 3] = [|v| v.clip[3] - 1e-5, |v| -v.clip[2], |v| v.clip[2] + v.clip[3]];

fn inside(vertex: &Vertex) -> bool {
    CLIP_PLANES.iter().all(|plane| plane(vertex) >= 0.0)
}

fn held_in_range(mut vertex: Vertex) -> Vertex {
    let [_, _, z, w] = vertex.clip;
    let z_over_w = z / w;
    if z_over_w > 0.0 && z_over_w < 1e-8 {
        vertex.clip[2] = 0.0;
    } else if z_over_w < -1.0 && z_over_w > -1.00001 {
        vertex.clip[2] = -w;
    }
    vertex
}

fn clip_triangle(triangle: [Vertex; 3], polygon: &mut Vec<Vertex>, spare: &mut Vec<Vertex>) {
    let triangle = triangle.map(held_in_range);
    polygon.clear();
    polygon.extend_from_slice(&triangle);
    if triangle.iter().all(inside) {
        return;
    }
    for plane in CLIP_PLANES {
        spare.clear();
        for (i, current) in polygon.iter().enumerate() {
            let next = &polygon[(i + 1) % polygon.len()];
            let (d0, d1) = (plane(current), plane(next));
            if d0 >= 0.0 {
                spare.push(*current);
            }
            if (d0 >= 0.0) != (d1 >= 0.0) {
                spare.push(current.lerp(next, d0 / (d0 - d1)));
            }
        }
        std::mem::swap(polygon, spare);
        if polygon.len() < 3 {
            polygon.clear();
            return;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DrawnTexture {
    pub(crate) addr: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: ColorFormat,
}

struct BoundTexture {
    texels: Arc<[[u8; 4]]>,
    drawn: Option<DrawnTexture>,
    linear: bool,
    wrap_s: Wrap,
    wrap_t: Wrap,
    width: u32,
    height: u32,
    border: [f32; 4],
    replacement: Option<Arc<crate::pack::Material>>,
    levels: u32,
    lod: Lod,
    lookup: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Lod {
    bias: i16,
    min: u8,
    max: u8,
    linear: bool,
    between: bool,
}

impl Lod {
    fn read(registers: &[u32], base: usize, levels: u32) -> Lod {
        let config = registers[base + 2];
        let lod = registers[base + 3];
        let max = ((lod >> 16) & 0xF).min(levels - 1);
        Lod {
            bias: ((lod << 19) as i32 >> 19) as i16,
            min: ((lod >> 24) & 0xF).min(max) as u8,
            max: max as u8,
            linear: config & 0x4 != 0,
            between: config & (1 << 24) != 0,
        }
    }
}

fn level_count(registers: &[u32], base: usize, width: u32, height: u32) -> u32 {
    let largest = (registers[base + 3] >> 16) & 0xF;
    1 + largest.min(width.trailing_zeros().min(height.trailing_zeros()).saturating_sub(3))
}

#[derive(Clone, Copy, Debug)]
struct Level {
    width: u32,
    height: u32,
    bytes: usize,
    texels: usize,
}

fn texture_levels(format: TextureFormat, width: u32, height: u32, levels: u32) -> impl Iterator<Item = Level> {
    let bits = format.bits_per_pixel() as u64;
    (0..levels).scan((0, 0), move |(bytes, texels), level| {
        let (width, height) = (width >> level, height >> level);
        let found = Level { width, height, bytes: *bytes, texels: *texels };
        *bytes += (width as u64 * height as u64 * bits).div_ceil(8) as usize;
        *texels += (width * height) as usize;
        Some(found)
    })
}

fn texture_bytes(format: TextureFormat, width: u32, height: u32, levels: u32) -> usize {
    let bits = format.bits_per_pixel() as u64;
    texture_levels(format, width, height, levels)
        .last()
        .map_or(0, |last| last.bytes + (last.width as u64 * last.height as u64 * bits).div_ceil(8) as usize)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Pass {
    #[default]
    Real,
    Twinned,
    Twin,
}

#[derive(Default)]
pub struct Resources {
    pub textures: TextureCache,
    pub light_tables: Tables,
    pub proctex_tables: crate::proctex::Tables,
    pub fog_table: crate::fog::Table,
    pub(crate) view: Option<View>,
    scratch: Option<Box<Scratch>>,
    pub(crate) fill: Vec<u8>,
    pub(crate) words: Vec<u32>,
    triangles: Vec<u32>,
    tex_env: crate::tev::LastTexEnv,
    lighting: crate::lighting::LastLighting,
    #[cfg(feature = "vulkan")]
    semantics: LastSemantics,
    #[cfg(feature = "vulkan")]
    pub(crate) hardware: Option<hardware::Hardware>,
}

impl Resources {
    pub(crate) fn hands_out(&self) -> bool {
        #[cfg(feature = "vulkan")]
        return shading_ahead() && self.hardware.as_ref().is_some_and(|hardware| !hardware.shades());
        #[cfg(not(feature = "vulkan"))]
        false
    }

    pub(crate) fn forget(&mut self) {
        self.textures.forget();
        self.tex_env = Default::default();
        self.lighting = Default::default();
        #[cfg(feature = "vulkan")]
        {
            self.semantics = Default::default();
            if let Some(hardware) = self.hardware.as_mut() {
                hardware.forget();
            }
        }
    }

    pub(crate) fn set_pass(&mut self, pass: Pass) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.hardware.as_mut() {
            hardware.pass = pass;
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = pass;
    }

    pub(crate) fn twins(&self) -> bool {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.hardware.as_ref() {
            return hardware.twins();
        }
        false
    }
}

#[derive(Default)]
struct Scratch {
    bytes: Vec<u8>,
    names: Names,
    unique: Vec<u32>,
    order: Vec<u32>,
    inputs: Vec<[Vec4; shader::INPUT_REGISTERS]>,
    plans: Plans,
    named: KeptNames,
    #[cfg(feature = "vulkan")]
    raw: hardware::RawInputs,
}

#[derive(Default)]
struct Names {
    named: Vec<(u32, u32)>,
    stamp: u32,
}

impl Names {
    fn unique(&mut self, indices: impl ExactSizeIterator<Item = u32> + Clone, unique: &mut Vec<u32>, order: &mut Vec<u32>) {
        let last = indices.clone().max().unwrap_or(0) as usize;
        if self.named.len() <= last {
            self.named.resize(last + 1, (0, 0));
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.named.fill((0, 0));
            self.stamp = 1;
        }
        unique.resize(indices.len(), 0);
        order.resize(indices.len(), 0);
        let mut count = 0;
        for (place, index) in order.iter_mut().zip(indices) {
            let named = &mut self.named[index as usize];
            let new = named.0 != self.stamp;
            *place = if new { count as u32 } else { named.1 };
            *named = (self.stamp, *place);
            unique[count] = index;
            count += new as usize;
        }
        unique.truncate(count);
    }
}

#[derive(Default)]
pub struct TextureCache {
    entries: zakuro_common::hash::IntMap<TextureKey, Decoded>,
    texels: usize,
    list: u64,
    written: Vec<(u32, u32, usize)>,
    writes: usize,
    pack: Option<Arc<crate::pack::Pack>>,
    rows: Vec<u8>,
    fast: Option<bool>,
    threaded_lookup: Option<bool>,
    upscale: TextureUpscale,
    redraw: bool,
    texts: std::collections::HashMap<u64, Arc<crate::pack::Material>>,
}

type TextureKey = (u32, TextureFormat, u32, u32, u32);

type Found = (Arc<[[u8; 4]]>, Option<Arc<crate::pack::Material>>);

struct Decoded {
    hash: u64,
    bytes: Vec<u8>,
    texels: Arc<[[u8; 4]]>,
    checked: (u64, usize),
    replacement: Lookup,
    watch: Option<u64>,
    changes: u32,
    changed: u64,
    pause: u64,
    upscaled: Upscaled,
    before: Upscaled,
    text: bool,
}

type Upscaled = Vec<(([Wrap; 2], bool, TextureUpscale), Arc<crate::pack::Material>)>;

type Lookup = Arc<std::sync::OnceLock<Option<Arc<crate::pack::Material>>>>;
fn found(lookup: &Lookup) -> Option<Arc<crate::pack::Material>> {
    lookup.get().cloned().flatten()
}

const KEPT_TEXTS: usize = 32;

const WRITING: u64 = 120;

const CACHED_TEXELS: usize = 64 * 1024 * 1024;

impl TextureCache {
    pub fn set_pack(&mut self, pack: Option<Arc<crate::pack::Pack>>) {
        self.pack = pack;
        self.entries.clear();
        self.texels = 0;
    }

    pub fn set_upscale(&mut self, upscale: TextureUpscale) {
        self.upscale = upscale;
        self.forget();
    }

    pub fn set_redraw(&mut self, redraw: bool) {
        self.redraw = redraw;
        crate::upscale::forget_text();
        self.forget();
    }

    fn upscaled(&mut self, key: TextureKey, wraps: [Wrap; 2], straight: bool, linear: bool) -> Option<Arc<crate::pack::Material>> {
        let (_, format, width, height, levels) = key;
        let filter = if linear { self.upscale } else { TextureUpscale::Off };
        let redraw = self.redraw && (linear || levels == 1) && crate::upscale::text(format, width, height, levels, wraps);
        let filtered = filter != TextureUpscale::Off && crate::upscale::worth(format, width, height);
        if !filtered && !redraw {
            return None;
        }
        let decoded = self.entries.get_mut(&key)?;
        if !matches!(decoded.replacement.get(), Some(None)) {
            return None;
        }
        let wraps = wraps.map(|wrap| if wrap == Wrap::ClampToBorder { Wrap::ClampToEdge } else { wrap });
        let way = (wraps, straight, filter);
        if let Some((_, material)) = decoded.upscaled.iter().find(|(made, _)| *made == way) {
            return Some(material.clone());
        }
        let mut hash = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&(decoded.hash, format, width, height, levels, wraps, straight, filter, redraw), &mut hash);
        let hash = std::hash::Hasher::finish(&hash);
        if let Some(material) = self.texts.get(&hash).filter(|_| redraw) {
            material.pass(false);
            decoded.upscaled.push((way, material.clone()));
            return Some(material.clone());
        }
        let before = decoded.before.iter().find(|(made, _)| *made == way).map(|(_, material)| material.clone()).filter(|before| !before.broken());
        let wait = match redraw {
            true if before.is_some() => 0,
            true => (2 * decoded.pause).clamp(if decoded.text { 2 } else { 20 }, 2 * WRITING),
            false => 30 << decoded.changes.min(6),
        };
        if decoded.changes > 0 && self.list - decoded.changed < wait {
            return None;
        }
        let game = crate::upscale::Job {
            texels: decoded.texels.clone(),
            width,
            height,
            levels,
            wraps,
            straight,
            filter,
            linear,
            redraw: redraw.then_some((format, key.0)),
            content: decoded.changes + 1,
            known: before.is_some(),
            redrawn: Default::default(),
        };
        let material = crate::pack::Material::upscaled(hash, game, before);
        decoded.upscaled.push((way, material.clone()));
        Some(material)
    }

    pub fn forget(&mut self) {
        self.entries.clear();
        self.texts.clear();
        self.texels = 0;
    }

    pub fn begin_list(&mut self) {
        self.list += 1;
        self.written.clear();
        self.writes = 0;
    }

    fn wrote(&mut self, addr: u32, size: u32) {
        self.writes += 1;
        match self.written.iter_mut().find(|(start, length, _)| (*start, *length) == (addr, size)) {
            Some(entry) => entry.2 = self.writes,
            None => self.written.push((addr, size, self.writes)),
        }
    }

    fn checked(&self, key: TextureKey, size: u32) -> Option<Found> {
        let decoded = self.entries.get(&key)?;
        let (list, writes) = decoded.checked;
        let addr = key.0;
        let overwritten = self
            .written
            .iter()
            .any(|&(start, length, at)| at > writes && start < addr.saturating_add(size) && addr < start.saturating_add(length));
        (list == self.list && !overwritten).then(|| (decoded.texels.clone(), found(&decoded.replacement)))
    }

    fn unchanged<M: GpuMemory>(&mut self, key: TextureKey, size: u32, memory: &mut M) -> Option<Found> {
        let decoded = self.entries.get_mut(&key)?;
        let watch = decoded.watch?;
        if !memory.unchanged(key.0, size, watch) {
            return None;
        }
        decoded.checked = (self.list, self.writes);
        Some((decoded.texels.clone(), found(&decoded.replacement)))
    }

    fn watch<M: GpuMemory>(&mut self, key: TextureKey, size: u32, memory: &mut M) {
        if let Some(decoded) = self.entries.get_mut(&key) {
            decoded.watch = memory.watch(key.0, size);
        }
    }

    fn make_room(&mut self, most: usize) {
        let mut entries: Vec<(u64, TextureKey)> = self.entries.iter().map(|(&key, decoded)| (decoded.checked.0, key)).collect();
        entries.sort_unstable_by_key(|&(list, _)| list);
        for (_, key) in entries {
            if self.texels <= most {
                break;
            }
            if let Some(decoded) = self.entries.remove(&key) {
                self.texels -= decoded.texels.len();
                crate::tally(4, 1);
            }
        }
    }

    fn decoded(&mut self, key: TextureKey, data: &[u8]) -> Found {
        let _timed = crate::timed(1);
        let (_, format, width, height, levels) = key;
        let hash = fingerprint(data);
        let checked = (self.list, self.writes);
        let threaded = *self.threaded_lookup.get_or_insert_with(|| crate::backend::renderer_options().is_none_or(|options| options.async_pack_lookup));
        if let Some(decoded) = self.entries.get_mut(&key) {
            if decoded.hash != hash && decoded.bytes.len() == data.len() && width % 8 == 0 && height % 8 == 0 {
                crate::count(0, 1);
                let mut copy: Arc<[[u8; 4]]> = Arc::from(&decoded.texels[..]);
                let texels = Arc::get_mut(&mut copy).expect("a copy no one else holds");
                let tile = 64 * format.bits_per_pixel() as usize / 8;
                for level in texture_levels(format, width, height, levels) {
                    let span = level.bytes..level.bytes + (level.width * level.height) as usize * tile / 64;
                    let (old, new) = (&decoded.bytes[span.clone()], &data[span]);
                    let tiles = old.chunks(tile).zip(new.chunks(tile)).enumerate();
                    for (index, (_, bytes)) in tiles.filter(|(_, (old, new))| old != new) {
                        let columns = level.width / 8;
                        let (tile_x, tile_y) = (index as u32 % columns * 8, index as u32 / columns * 8);
                        let whole = bytes.len() == tile;
                        let same = (self.fast == Some(true) && whole).then(|| crate::texture::decode_texture(bytes, format, 8, 8)).flatten();
                        if let Some(same) = same {
                            for (row, line) in same.chunks_exact(8).enumerate() {
                                let start = level.texels + (tile_y as usize + row) * level.width as usize + tile_x as usize;
                                texels[start..start + 8].copy_from_slice(line);
                            }
                            continue;
                        }
                        for y in tile_y..tile_y + 8 {
                            for x in tile_x..tile_x + 8 {
                                texels[level.texels + (y * level.width + x) as usize] =
                                    crate::texture::sample_texel(new, format, level.width, x, y);
                            }
                        }
                    }
                }
                decoded.bytes.copy_from_slice(data);
                decoded.hash = hash;
                let same = self.list - decoded.changed;
                if decoded.changes > 0 && same < WRITING {
                    decoded.pause = decoded.pause.max(same);
                }
                decoded.changes = decoded.changes.saturating_add(1);
                if self.redraw && decoded.changes.is_power_of_two() && decoded.changes >= 32 {
                    crate::upscale::note_changing(key, decoded.changes + 1, decoded.pause);
                }
                decoded.changed = self.list;
                let grown = self.redraw && levels == 1 && decoded.texels.iter().zip(copy.iter()).all(|(old, new)| old == new || old[3] == 0);
                let asked = std::mem::take(&mut decoded.upscaled);
                asked.iter().for_each(|(_, material)| material.pass(true));
                if !asked.is_empty() {
                    decoded.before = asked.into_iter().filter(|(_, material)| material.is_text()).collect();
                    decoded.text = !decoded.before.is_empty();
                    if self.texts.len() >= KEPT_TEXTS {
                        self.texts.clear();
                    }
                    self.texts.extend(decoded.before.iter().map(|(_, material)| (material.hash(), material.clone())));
                }
                if !grown {
                    decoded.before.clear();
                }
                decoded.texels = copy;
                decoded.replacement = lookup(&self.pack, threaded, &mut self.rows, data, &decoded.texels, key);
            }
            if decoded.hash == hash {
                decoded.checked = checked;
                return (decoded.texels.clone(), found(&decoded.replacement));
            }
        }
        let fast = *self.fast.get_or_insert_with(|| crate::backend::renderer_options().is_none_or(|options| options.fast_texture_decode));
        let mut texels: Vec<[u8; 4]> = Vec::new();
        for level in texture_levels(format, width, height, levels) {
            let data = &data[level.bytes..];
            let blocks = if fast && matches!(format, TextureFormat::Etc1 | TextureFormat::Etc1A4) {
                crate::texture::decode_etc1_texture(data, format, level.width, level.height)
            } else if fast {
                crate::texture::decode_texture(data, format, level.width, level.height)
            } else {
                None
            };
            match blocks {
                Some(blocks) if texels.is_empty() => texels = blocks,
                Some(blocks) => texels.extend_from_slice(&blocks),
                None => texels.extend(
                    (0..level.height)
                        .flat_map(|y| (0..level.width).map(move |x| (x, y)))
                        .map(|(x, y)| crate::texture::sample_texel(data, format, level.width, x, y)),
                ),
            }
        }
        crate::count(0, 1);
        let texels: Arc<[[u8; 4]]> = texels.into();
        let count = texels.len();
        if self.texels + count > CACHED_TEXELS {
            self.make_room(CACHED_TEXELS / 16 * 15);
        }
        let replacement = lookup(&self.pack, threaded, &mut self.rows, data, &texels, key);
        let decoded = Decoded {
            hash,
            bytes: data.to_vec(),
            texels: texels.clone(),
            checked,
            replacement: replacement.clone(),
            watch: None,
            changes: 0,
            changed: 0,
            pause: 0,
            upscaled: Vec::new(),
            before: Vec::new(),
            text: false,
        };
        let replacement = found(&replacement);
        if let Some(old) = self.entries.insert(key, decoded) {
            self.texels -= old.texels.len();
        }
        self.texels += count;
        (texels, replacement)
    }
}

fn lookup(pack: &Option<Arc<crate::pack::Pack>>, threaded: bool, rows: &mut Vec<u8>, data: &[u8], texels: &Arc<[[u8; 4]]>, key: TextureKey) -> Lookup {
    let result: Lookup = Arc::default();
    match pack {
        Some(pack) if threaded && !crate::pack::recording() => {
            let (pack, set, data, texels) = (pack.clone(), result.clone(), data.to_vec(), texels.clone());
            crate::pack::look_up(move || {
                let _ = set.set(picture_for(Some(&pack), &data, &texels, key, &mut Vec::new()));
            });
        }
        _ => {
            let _timed = crate::timed(6);
            let _ = result.set(picture_for(pack.as_deref(), data, texels, key, rows));
        }
    }
    result
}

fn picture_for(
    pack: Option<&crate::pack::Pack>,
    data: &[u8],
    texels: &[[u8; 4]],
    key: TextureKey,
    rows: &mut Vec<u8>,
) -> Option<Arc<crate::pack::Material>> {
    let (_, format, width, height, _) = key;
    let (data, texels) = (&data[..texture_bytes(format, width, height, 1)], &texels[..(width * height) as usize]);
    if crate::pack::recording() {
        crate::pack::record(data, texels, format, width, height);
    }
    pack?.find(data, format, width, height, rows)
}

fn fingerprint(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517C_C1B7_2722_0A95;
    let step = |hash: u64, word: u64| (hash.rotate_left(5) ^ word).wrapping_mul(K);
    let mut lanes = [bytes.len() as u64, 1, 2, 3];
    let (blocks, rest) = bytes.as_chunks::<32>();
    for block in blocks {
        for (lane, word) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
            *lane = step(*lane, u64::from_le_bytes(*word));
        }
    }
    let hash = lanes.into_iter().fold(0, step);
    rest.iter().fold(hash, |hash, &byte| step(hash, byte as u64))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Wrap {
    ClampToEdge,
    ClampToBorder,
    Repeat,
    MirroredRepeat,
}

impl Wrap {
    fn from_raw(value: u32) -> Wrap {
        match value & 0x7 {
            0 | 4 => Wrap::ClampToEdge,
            1 | 5 => Wrap::ClampToBorder,
            3 => Wrap::MirroredRepeat,
            _ => Wrap::Repeat,
        }
    }

    pub(crate) fn apply(self, coordinate: i32, size: u32) -> u32 {
        let size = size as i32;
        let wrapped = match self {
            Wrap::ClampToEdge | Wrap::ClampToBorder => coordinate.clamp(0, size - 1),
            Wrap::Repeat => coordinate.rem_euclid(size),
            Wrap::MirroredRepeat => {
                let period = coordinate.rem_euclid(size * 2);
                if period < size {
                    period
                } else {
                    size * 2 - 1 - period
                }
            }
        };
        wrapped as u32
    }
}

impl BoundTexture {
    fn texel(&self, level: u32, x: i32, y: i32) -> [f32; 4] {
        let (width, height) = (self.width >> level, self.height >> level);
        let outside = |wrap: Wrap, coordinate: i32, size: u32| {
            wrap == Wrap::ClampToBorder && !(0..size as i32).contains(&coordinate)
        };
        if outside(self.wrap_s, x, width) || outside(self.wrap_t, y, height) {
            return self.border;
        }
        let x = self.wrap_s.apply(x, width);
        let y = self.wrap_t.apply(y, height);
        let start: u32 = (0..level).map(|level| (self.width >> level) * (self.height >> level)).sum();
        self.texels[(start + y * width + x) as usize].map(|c| c as f32 / 255.0)
    }

    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        self.sample_level(0, u, v, self.linear)
    }

    fn sample_at(&self, u: f32, v: f32, level: f32) -> [f32; 4] {
        let lod = self.lod;
        let level = (level + lod.bias as f32 / 256.0).clamp(lod.min as f32, lod.max as f32);
        if !(level > 0.0) {
            return self.sample(u, v);
        }
        if !lod.between {
            let nearest = ((level + 0.5).ceil() - 1.0) as u32;
            return self.sample_level(nearest, u, v, lod.linear);
        }
        let larger = level.floor() as u32;
        let smaller = (larger + 1).min(lod.max as u32);
        let blend = level - larger as f32;
        let (a, b) = (self.sample_level(larger, u, v, lod.linear), self.sample_level(smaller, u, v, lod.linear));
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * blend)
    }

    fn sample_level(&self, level: u32, u: f32, v: f32, linear: bool) -> [f32; 4] {
        let fx = u * (self.width >> level) as f32;
        let fy = (1.0 - v) * (self.height >> level) as f32;

        if !linear {
            return self.texel(level, fx.floor() as i32, fy.floor() as i32);
        }

        let fx = fx - 0.5;
        let fy = fy - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = fx - x0;
        let ty = fy - y0;
        let (x0, y0) = (x0 as i32, y0 as i32);

        let a = self.texel(level, x0, y0);
        let b = self.texel(level, x0 + 1, y0);
        let c = self.texel(level, x0, y0 + 1);
        let d = self.texel(level, x0 + 1, y0 + 1);
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bottom = c[i] + (d[i] - c[i]) * tx;
            top + (bottom - top) * ty
        })
    }
}

const TEXTURE_UNIT_BASES: [usize; 3] = [0x081, 0x091, 0x099];

fn empty_texture() -> BoundTexture {
    static TEXELS: std::sync::OnceLock<Arc<[[u8; 4]]>> = std::sync::OnceLock::new();
    BoundTexture {
        texels: TEXELS.get_or_init(|| Arc::from([[0u8; 4]].as_slice())).clone(),
        drawn: None,
        linear: false,
        wrap_s: Wrap::Repeat,
        wrap_t: Wrap::Repeat,
        width: 1,
        height: 1,
        border: [0.0; 4],
        replacement: None,
        levels: 1,
        lod: Lod::default(),
        lookup: false,
    }
}

fn bind_texture<M: GpuMemory>(
    registers: &[u32],
    memory: &mut M,
    cache: &mut TextureCache,
    unit: usize,
    drawn: Option<DrawnTexture>,
    past: bool,
) -> Option<BoundTexture> {
    if registers[REG_TEXTURE_CONFIG] & (1 << unit) == 0 {
        return None;
    }

    let base = TEXTURE_UNIT_BASES[unit];
    let dimensions = registers[base + 1];
    let height = dimensions & 0x7FF;
    let width = (dimensions >> 16) & 0x7FF;
    if width == 0 || height == 0 {
        return Some(empty_texture());
    }

    let format_register = if unit == 0 { base + 13 } else { base + 5 };
    let format = crate::texture::TextureFormat::from_raw(registers[format_register]);
    let address = loc_register(registers, base + 4);
    if address == 0 {
        return Some(empty_texture());
    }

    let addr = memory.translate(address);
    log::trace!("texture unit {unit}: 0x{address:08X} -> 0x{addr:08X}, {width}x{height} {format:?}");
    let levels = if drawn.is_some() { 1 } else { level_count(registers, base, width, height) };
    let size = texture_bytes(format, width, height, levels);

    let key = (addr, format, width, height, levels);
    let (texels, replacement) = match (drawn, cache.checked(key, size as u32)) {
        (Some(_), _) if !past => (Arc::default(), None),
        (_, Some(found)) => found,
        (_, None) => match cache.unchanged(key, size as u32, memory) {
            Some(found) => found,
            None => {
                let found = match memory.slice(addr, size) {
                    Some(data) => cache.decoded(key, data),
                    None => {
                        let mut data = vec![0u8; size];
                        memory.read(addr, &mut data);
                        cache.decoded(key, &data)
                    }
                };
                cache.watch(key, size as u32, memory);
                found
            }
        },
    };

    let config = registers[base + 2];
    let linear = config & 0x2 != 0;
    let (wrap_t, wrap_s) = (Wrap::from_raw(config >> 8), Wrap::from_raw(config >> 12));
    let lookup = (unit == 0 && !matches!(config >> 28 & 7, 0 | 3)) || crate::lighting::shadow_unit(registers, unit);
    let mut replacement = replacement.filter(|_| drawn.is_none());
    if (cache.upscale != TextureUpscale::Off || cache.redraw) && replacement.is_none() && drawn.is_none() && (linear || cache.redraw) && !lookup && !reads_normals(registers, unit) {
        let added = registers[REG_COLOR_OPERATION] & 0x100 != 0 && registers[REG_BLEND_FUNC] >> 16 & 0xF == 1 && registers[REG_BLEND_FUNC] >> 20 & 0xF != 0;
        replacement = cache.upscaled(key, [wrap_s, wrap_t], !added, linear);
    }
    Some(BoundTexture {
        texels,
        drawn,
        linear,
        wrap_t,
        wrap_s,
        width,
        height,
        border: registers[base].to_le_bytes().map(|c| c as f32 / 255.0),
        replacement,
        levels,
        lod: Lod::read(registers, base, levels),
        lookup,
    })
}

fn reads_normals(registers: &[u32], unit: usize) -> bool {
    crate::lighting::bump_unit(registers, unit)
        || [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8].into_iter().any(|stage| {
            let source = |input: u32| registers[stage] >> (input * 4) & 0xF;
            matches!(registers[stage + 2] & 0xF, 6 | 7) && (0..2).any(|input| source(input) == 3 + unit as u32)
        })
}

#[cfg(feature = "vulkan")]
fn drawn_texture<M: GpuMemory>(registers: &[u32], memory: &M, unit: usize) -> Option<DrawnTexture> {
    use crate::texture::TextureFormat;
    if registers[REG_TEXTURE_CONFIG] & (1 << unit) == 0 {
        return None;
    }
    let base = TEXTURE_UNIT_BASES[unit];
    let dimensions = registers[base + 1];
    let (height, width) = (dimensions & 0x7FF, (dimensions >> 16) & 0x7FF);
    let format_register = if unit == 0 { base + 13 } else { base + 5 };
    let format = match TextureFormat::from_raw(registers[format_register]) {
        TextureFormat::Rgba8 => ColorFormat::Rgba8,
        TextureFormat::Rgb8 => ColorFormat::Rgb8,
        TextureFormat::Rgba5551 => ColorFormat::Rgb5A1,
        TextureFormat::Rgb565 => ColorFormat::Rgb565,
        TextureFormat::Rgba4 => ColorFormat::Rgba4,
        _ => return None,
    };
    let address = loc_register(registers, base + 4);
    (width != 0 && height != 0 && address != 0).then(|| DrawnTexture { addr: memory.translate(address), width, height, format })
}

#[cfg(feature = "vulkan")]
fn texture_range<M: GpuMemory>(registers: &[u32], memory: &M, unit: usize) -> Option<(u32, u32)> {
    if registers[REG_TEXTURE_CONFIG] & (1 << unit) == 0 {
        return None;
    }
    let base = TEXTURE_UNIT_BASES[unit];
    let dimensions = registers[base + 1];
    let (height, width) = (dimensions & 0x7FF, (dimensions >> 16) & 0x7FF);
    let format_register = if unit == 0 { base + 13 } else { base + 5 };
    let format = crate::texture::TextureFormat::from_raw(registers[format_register]);
    let address = loc_register(registers, base + 4);
    if width == 0 || height == 0 || address == 0 {
        return None;
    }
    let size = texture_bytes(format, width, height, level_count(registers, base, width, height));
    Some((memory.translate(address), size as u32))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compare {
    Never,
    Always,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

impl Compare {
    fn from_raw(value: u32) -> Compare {
        match value & 0x7 {
            0 => Compare::Never,
            1 => Compare::Always,
            2 => Compare::Equal,
            3 => Compare::NotEqual,
            4 => Compare::Less,
            5 => Compare::LessOrEqual,
            6 => Compare::Greater,
            _ => Compare::GreaterOrEqual,
        }
    }

    fn passes<T: PartialOrd>(self, value: T, reference: T) -> bool {
        match self {
            Compare::Never => false,
            Compare::Always => true,
            Compare::Equal => value == reference,
            Compare::NotEqual => value != reference,
            Compare::Less => value < reference,
            Compare::LessOrEqual => value <= reference,
            Compare::Greater => value > reference,
            Compare::GreaterOrEqual => value >= reference,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct AlphaTest {
    function: Compare,
    reference: u8,
}

impl AlphaTest {
    fn read(registers: &[u32]) -> Option<AlphaTest> {
        let config = registers[REG_ALPHA_TEST];
        (config & 1 != 0).then(|| AlphaTest {
            function: Compare::from_raw(config >> 4),
            reference: ((config >> 8) & 0xFF) as u8,
        })
    }

    fn passes(&self, alpha: u8) -> bool {
        self.function.passes(alpha, self.reference)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StencilOp {
    Keep,
    Zero,
    Replace,
    IncrementSaturate,
    DecrementSaturate,
    Invert,
    IncrementWrap,
    DecrementWrap,
}

impl StencilOp {
    fn from_raw(value: u32) -> StencilOp {
        match value & 0x7 {
            0 => StencilOp::Keep,
            1 => StencilOp::Zero,
            2 => StencilOp::Replace,
            3 => StencilOp::IncrementSaturate,
            4 => StencilOp::DecrementSaturate,
            5 => StencilOp::Invert,
            6 => StencilOp::IncrementWrap,
            _ => StencilOp::DecrementWrap,
        }
    }

    fn apply(self, value: u8, reference: u8) -> u8 {
        match self {
            StencilOp::Keep => value,
            StencilOp::Zero => 0,
            StencilOp::Replace => reference,
            StencilOp::IncrementSaturate => value.saturating_add(1),
            StencilOp::DecrementSaturate => value.saturating_sub(1),
            StencilOp::Invert => !value,
            StencilOp::IncrementWrap => value.wrapping_add(1),
            StencilOp::DecrementWrap => value.wrapping_sub(1),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Stencil {
    function: Compare,
    reference: u8,
    compare_mask: u8,
    write_mask: u8,
    fail: StencilOp,
    depth_fail: StencilOp,
    pass: StencilOp,
}

impl Stencil {
    fn read(registers: &[u32], writable: bool) -> Option<Stencil> {
        let test = registers[REG_STENCIL_TEST];
        let op = registers[REG_STENCIL_OP];
        let enabled = test & 1 != 0;
        let changes = writable && (test >> 8) & 0xFF != 0 && op & 0x777 != 0;
        if !enabled && !changes {
            return None;
        }
        Some(Stencil {
            function: if enabled { Compare::from_raw(test >> 4) } else { Compare::Always },
            write_mask: (test >> 8) as u8,
            reference: (test >> 16) as u8,
            compare_mask: (test >> 24) as u8,
            fail: StencilOp::from_raw(op),
            depth_fail: StencilOp::from_raw(op >> 4),
            pass: StencilOp::from_raw(op >> 8),
        })
    }

    fn passes(&self, stored: u8) -> bool {
        self.function
            .passes(self.reference & self.compare_mask, stored & self.compare_mask)
    }

    fn update(&self, stored: u8, op: StencilOp) -> u8 {
        let new = op.apply(stored, self.reference);
        (stored & !self.write_mask) | (new & self.write_mask)
    }
}

struct DepthStencil {
    addr: u32,
    bytes: u32,
    test: Option<Compare>,
    write_depth: bool,
    stencil: Option<Stencil>,
    write_stencil: bool,
}

impl DepthStencil {
    fn read<M: GpuMemory>(registers: &[u32], memory: &M) -> Option<DepthStencil> {
        let mask = registers[REG_DEPTH_COLOR_MASK];
        let writable = registers[REG_DEPTH_STENCIL_WRITE] != 0;
        let format = registers[REG_DEPTH_BUFFER_FORMAT] & 0x3;
        let test = (mask & 1 != 0).then(|| Compare::from_raw(mask >> 4));
        let write_depth = writable && mask & (1 << 12) != 0;
        let stencil = if format == 3 { Stencil::read(registers, writable) } else { None };
        if test.is_none() && !write_depth && stencil.is_none() {
            return None;
        }
        Some(DepthStencil {
            addr: memory.translate(loc_register(registers, REG_DEPTH_BUFFER_ADDRESS)),
            bytes: match format {
                0 => 2,
                2 => 3,
                _ => 4,
            },
            test,
            write_depth,
            stencil,
            write_stencil: writable,
        })
    }

    fn read_sample(&self, surface: &mut Band, index: u32) -> (f32, u8) {
        let mut raw = [0u8; 4];
        raw[..self.bytes as usize].copy_from_slice(surface.at(index));
        let value = u32::from_le_bytes(raw);
        match self.bytes {
            2 => (value as f32 / 65535.0, 0),
            _ => ((value & 0x00FF_FFFF) as f32 / 16_777_215.0, (value >> 24) as u8),
        }
    }

    fn write_depth(&self, surface: &mut Band, index: u32, depth: f32) {
        let sample = surface.at(index);
        if self.bytes == 2 {
            sample.copy_from_slice(&((depth * 65535.0) as u16).to_le_bytes());
        } else {
            sample[..3].copy_from_slice(&((depth * 16_777_215.0) as u32).to_le_bytes()[..3]);
        }
    }

    fn write_stencil(&self, surface: &mut Band, index: u32, value: u8) {
        if self.write_stencil && self.bytes == 4 {
            surface.at(index)[3] = value;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DepthMap {
    scale: f32,
    offset: f32,
    w_buffer: bool,
}

impl DepthMap {
    fn read(registers: &[u32]) -> DepthMap {
        DepthMap {
            scale: read_float24(registers, REG_VIEWPORT_DEPTH_RANGE),
            offset: read_float24(registers, REG_VIEWPORT_DEPTH_NEAR),
            w_buffer: registers[REG_DEPTHMAP_ENABLE] & 1 == 0,
        }
    }
}

struct Surface {
    base: u32,
    bytes: u32,
    first: u32,
    data: Vec<u8>,
}

impl Surface {
    fn load<M: GpuMemory>(memory: &mut M, base: u32, bytes: u32, width: u32, height: u32, rows: Range<u32>) -> Surface {
        let tile_row = width / 8 * 64 * bytes;
        let total = height.div_ceil(8) * tile_row;
        let spill = if width.is_multiple_of(8) { 0 } else { 64 * bytes };
        let first = rows.start / 8 * tile_row;
        let end = (rows.end.div_ceil(8) * tile_row + spill).min(total).max(first);
        let mut data = vec![0u8; (end - first) as usize];
        memory.read(base + first, &mut data);
        Surface { base, bytes, first, data }
    }

    fn store<M: GpuMemory>(&self, memory: &mut M) {
        memory.write(self.base + self.first, &self.data);
    }

    fn whole(&mut self) -> Band<'_> {
        Band { bytes: self.bytes, first: self.first, data: &mut self.data }
    }

    fn tile_rows(&mut self, width: u32) -> Vec<Band<'_>> {
        let tile_row = (width / 8 * 64 * self.bytes) as usize;
        let (bytes, first) = (self.bytes, self.first);
        self.data
            .chunks_mut(tile_row)
            .enumerate()
            .map(|(i, data)| Band { bytes, first: first + (i * tile_row) as u32, data })
            .collect()
    }
}

struct Band<'a> {
    bytes: u32,
    first: u32,
    data: &'a mut [u8],
}

impl Band<'_> {
    fn at(&mut self, index: u32) -> &mut [u8] {
        let offset = (index * self.bytes - self.first) as usize;
        &mut self.data[offset..offset + self.bytes as usize]
    }
}

struct ColorTarget {
    addr: u32,
    left: i32,
    bottom: i32,
    right: i32,
    top: i32,
    buffer_width: u32,
    buffer_height: u32,
    format: ColorFormat,
    write: [bool; 4],
}

#[derive(Debug, Default, Clone, Copy)]
struct FillStats {
    written: u32,
    depth_failed: u32,
    stencil_failed: u32,
    alpha_failed: u32,
}

impl FillStats {
    fn add(&mut self, other: FillStats) {
        self.written += other.written;
        self.depth_failed += other.depth_failed;
        self.stencil_failed += other.stencil_failed;
        self.alpha_failed += other.alpha_failed;
    }
}

struct DrawState<'a> {
    target: ColorTarget,
    depth_map: DepthMap,
    depth_stencil: Option<DepthStencil>,
    tex_env: &'a crate::tev::TexEnv,
    alpha_test: Option<AlphaTest>,
    blend: Option<crate::blend::Blend>,
    logic_op: Option<crate::blend::LogicOp>,
    textures: &'a [Option<BoundTexture>; 3],
    texture2_uses_coord1: bool,
    texture0_projected: bool,
    lighting: Option<&'a Lighting>,
    tables: &'a Tables,
    proctex: Option<crate::proctex::ProcTex<'a>>,
    proctex_tables: &'a crate::proctex::Tables,
    fog: Option<crate::fog::Fog<'a>>,
    fog_table: &'a crate::fog::Table,
}

#[cfg(feature = "vulkan")]
impl DrawState<'_> {
    fn hardware<'a>(&'a self, registers: &'a [u32], geometry: hardware::Geometry<'a>) -> hardware::Draw<'a> {
        let target = &self.target;
        hardware::Draw {
            registers,
            target: target.addr,
            format: target.format,
            width: target.buffer_width,
            height: target.buffer_height,
            scissor: [target.left, target.bottom, target.right, target.top],
            depth: self.depth_stencil.as_ref().map(|d| (d.addr, d.bytes)),
            depth_map: self.depth_map,
            geometry,
            textures: self.textures,
            lighting: self.lighting,
            tables: self.tables,
            proctex: self.proctex.is_some(),
            proctex_tables: self.proctex_tables,
            fog: self.fog.is_some(),
            fog_table: self.fog_table,
        }
    }
}

fn fill_triangle(
    color_surface: Option<&mut Band>,
    mut depth_surface: Option<&mut Band>,
    rows: Range<i32>,
    [a, b, c]: [Screen; 3],
    state: &DrawState,
    stats: &mut FillStats,
) {
    let target = &state.target;
    let min_x = (a.x.min(b.x).min(c.x).floor() as i32).max(target.left);
    let max_x = (a.x.max(b.x).max(c.x).ceil() as i32).min(target.right);
    let min_y = (a.y.min(b.y).min(c.y).floor() as i32).max(target.bottom).max(rows.start);
    let max_y = (a.y.max(b.y).max(c.y).ceil() as i32).min(target.top).min(rows.end);
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    let flip = |mut vertex: Screen| {
        let q = vertex.quaternion_over_w;
        if (0..4).map(|i| q[i] * a.quaternion_over_w[i]).sum::<f32>() < 0.0 {
            vertex.quaternion_over_w = q.map(|c| -c);
        }
        vertex
    };
    let (b, c) = (flip(b), flip(c));

    let mut area = Edge::new(&a, &b).at(fixed(c.x), fixed(c.y));
    let (b, c) = if area < 0 {
        area = -area;
        (c, b)
    } else {
        (b, c)
    };
    if area == 0 {
        return;
    }
    let inverse_area = 1.0 / area as f32;
    let edges = [Edge::new(&b, &c), Edge::new(&c, &a), Edge::new(&a, &b)];
    let steps = [edges.map(|edge| (-edge.dy * 16) as f32 * inverse_area), edges.map(|edge| (edge.dx * 16) as f32 * inverse_area)];
    let weigh = |weights: &[f32; 3], values: [f32; 3]| weights[0] * values[0] + weights[1] * values[1] + weights[2] * values[2];

    let bpp = target.format.bytes_per_pixel();
    let mut color_surface = color_surface;
    let writes_color = color_surface.is_some();
    let partial_write = writes_color && !target.write.iter().all(|&w| w);
    let any_texture = state.textures.iter().any(Option::is_some) || state.proctex.is_some();
    let mut pixel = [0u8; 4];

    for y in min_y..max_y {
        for x in min_x..max_x {
            let (px, py) = (x as i64 * 16 + 8, y as i64 * 16 + 8);

            let values = edges.map(|edge| edge.at(px, py));
            if !edges.iter().zip(values).all(|(edge, value)| edge.covers(value)) {
                continue;
            }
            let [w0, w1, w2] = values.map(|value| value as f32 * inverse_area);

            let inv_w = w0 * a.inv_w + w1 * b.inv_w + w2 * c.inv_w;
            if inv_w.abs() < 1e-8 {
                continue;
            }
            let w = 1.0 / inv_w;

            let mut depth = (w0 * a.z + w1 * b.z + w2 * c.z) * state.depth_map.scale
                + state.depth_map.offset;
            if state.depth_map.w_buffer {
                depth *= w;
            }
            let depth = depth.clamp(0.0, 1.0);

            let row = target.buffer_height - 1 - y as u32;
            let index = crate::format::morton_offset(x as u32, row, target.buffer_width, 1);

            let stored = state
                .depth_stencil
                .as_ref()
                .zip(depth_surface.as_deref_mut())
                .map(|(buffer, surface)| buffer.read_sample(surface, index));
            if let (Some(buffer), Some((stored_depth, _))) = (&state.depth_stencil, stored) {
                if buffer.stencil.is_none()
                    && buffer.test.is_some_and(|test| !test.passes(depth, stored_depth))
                {
                    stats.depth_failed += 1;
                    continue;
                }
            }

            let interpolate = |values: [f32; 3]| (w0 * values[0] + w1 * values[1] + w2 * values[2]) * w;
            let color: Vec4 = std::array::from_fn(|i| {
                interpolate([a.color_over_w[i], b.color_over_w[i], c.color_over_w[i]]).clamp(0.0, 1.0)
            });

            let mut samples = [[0.0f32, 0.0, 0.0, 1.0]; 4];
            if any_texture {
                for (unit, texture) in state.textures.iter().enumerate() {
                    let Some(texture) = texture else { continue };
                    let set = match unit {
                        2 if state.texture2_uses_coord1 => 1,
                        unit => unit,
                    };
                    let us = [a.texcoords_over_w[set][0], b.texcoords_over_w[set][0], c.texcoords_over_w[set][0]];
                    let vs = [a.texcoords_over_w[set][1], b.texcoords_over_w[set][1], c.texcoords_over_w[set][1]];
                    let (u, v) = (interpolate(us), interpolate(vs));
                    let projected = unit == 0 && state.texture0_projected;
                    let qs = [a.texcoord0_w_over_w, b.texcoord0_w_over_w, c.texcoord0_w_over_w];
                    let (u, v) = match projected {
                        true => {
                            let q = interpolate(qs);
                            (u / q, v / q)
                        }
                        false => (u, v),
                    };
                    samples[unit] = match texture.levels {
                        1 => texture.sample(u, v),
                        _ => {
                            let over = if projected { qs } else { [a.inv_w, b.inv_w, c.inv_w] };
                            let denominator = weigh(&[w0, w1, w2], over);
                            let rate = |step: &[f32; 3]| {
                                let change = weigh(step, over);
                                let du = (weigh(step, us) - u * change) / denominator * texture.width as f32;
                                let dv = (weigh(step, vs) - v * change) / denominator * texture.height as f32;
                                du * du + dv * dv
                            };
                            texture.sample_at(u, v, 0.5 * rate(&steps[0]).max(rate(&steps[1])).log2())
                        }
                    };
                }
                if let Some(proctex) = &state.proctex {
                    let set = proctex.coordinates;
                    let u = interpolate([a.texcoords_over_w[set][0], b.texcoords_over_w[set][0], c.texcoords_over_w[set][0]]);
                    let v = interpolate([a.texcoords_over_w[set][1], b.texcoords_over_w[set][1], c.texcoords_over_w[set][1]]);
                    samples[3] = proctex.sample(u, v);
                }
            }

            let fragment = state.lighting.map(|lighting| {
                let quaternion = std::array::from_fn(|i| {
                    interpolate([a.quaternion_over_w[i], b.quaternion_over_w[i], c.quaternion_over_w[i]])
                });
                let view = std::array::from_fn(|i| interpolate([a.view_over_w[i], b.view_over_w[i], c.view_over_w[i]]));
                lighting.shade(state.tables, quaternion, view, &samples)
            });
            let combined = state.tex_env.apply(color, samples, fragment);
            let mut rgba = combined.map(|c| (c * 255.0) as u8);

            if let Some(test) = state.alpha_test {
                if !test.passes(rgba[3]) {
                    stats.alpha_failed += 1;
                    continue;
                }
            }
            if let Some(fog) = &state.fog {
                fog.apply(&mut rgba, depth);
            }

            if let (Some(buffer), Some((stored_depth, stored_stencil)), Some(surface)) =
                (&state.depth_stencil, stored, depth_surface.as_deref_mut())
            {
                if let Some(stencil) = &buffer.stencil {
                    if !stencil.passes(stored_stencil) {
                        buffer.write_stencil(surface, index, stencil.update(stored_stencil, stencil.fail));
                        stats.stencil_failed += 1;
                        continue;
                    }
                }
                let depth_passes = buffer.test.is_none_or(|test| test.passes(depth, stored_depth));
                if let Some(stencil) = &buffer.stencil {
                    let op = if depth_passes { stencil.pass } else { stencil.depth_fail };
                    buffer.write_stencil(surface, index, stencil.update(stored_stencil, op));
                }
                if !depth_passes {
                    stats.depth_failed += 1;
                    continue;
                }
                if buffer.write_depth {
                    buffer.write_depth(surface, index, depth);
                }
            }

            let Some(surface) = color_surface.as_deref_mut() else { continue };

            if state.blend.is_some() || state.logic_op.is_some() || partial_write {
                pixel[..bpp].copy_from_slice(surface.at(index));
                let existing = target.format.decode(&pixel[..bpp]);
                if let Some(blend) = &state.blend {
                    let blended = blend.apply(
                        rgba.map(|c| c as f32 / 255.0),
                        existing.map(|c| c as f32 / 255.0),
                    );
                    rgba = blended.map(|c| (c * 255.0) as u8);
                } else if let Some(op) = state.logic_op {
                    rgba = std::array::from_fn(|channel| op.apply(rgba[channel], existing[channel]));
                }
                for channel in 0..4 {
                    if !target.write[channel] {
                        rgba[channel] = existing[channel];
                    }
                }
            }

            target.format.encode(rgba, &mut pixel[..bpp]);
            surface.at(index).copy_from_slice(&pixel[..bpp]);
            stats.written += 1;
        }
    }
}

type Piece<'a> = (Option<Band<'a>>, Option<Band<'a>>, Range<i32>);

const PARALLEL_PIXELS: f32 = 4096.0;

fn fill(
    color: &mut Option<Surface>,
    depth: &mut Option<Surface>,
    triangles: &[[Screen; 3]],
    rows: Range<i32>,
    state: &DrawState,
    stats: &mut FillStats,
) {
    let target = &state.target;
    let area: f32 = triangles
        .iter()
        .map(|t| {
            let (x, y) = (t.map(|v| v.x), t.map(|v| v.y));
            let span = |c: [f32; 3]| c.iter().copied().fold(f32::MIN, f32::max) - c.iter().copied().fold(f32::MAX, f32::min);
            span(x) * span(y)
        })
        .sum();
    if area < PARALLEL_PIXELS || !target.buffer_width.is_multiple_of(8) {
        let mut color_band = color.as_mut().map(Surface::whole);
        let mut depth_band = depth.as_mut().map(Surface::whole);
        for &triangle in triangles {
            fill_triangle(color_band.as_mut(), depth_band.as_mut(), rows.clone(), triangle, state, stats);
        }
        return;
    }

    let width = target.buffer_width;
    let height = target.buffer_height as i32;
    let first_tile_row = color.as_ref().or(depth.as_ref()).map_or(0, |s| s.first / (width / 8 * 64 * s.bytes)) as i32;
    let colors = color.as_mut().map(|surface| surface.tile_rows(width));
    let depths = depth.as_mut().map(|surface| surface.tile_rows(width));
    let count = colors.as_ref().or(depths.as_ref()).map_or(0, Vec::len);
    let mut colors = colors.map(|bands| bands.into_iter().map(Some).collect::<Vec<_>>());
    let mut depths = depths.map(|bands| bands.into_iter().map(Some).collect::<Vec<_>>());
    let pieces: Vec<Piece> = (0..count)
        .map(|i| {
            let t = first_tile_row + i as i32;
            let band_rows = (height - 8 * t - 8).max(rows.start)..(height - 8 * t).min(rows.end);
            let color_band = colors.as_mut().and_then(|bands| bands[i].take());
            let depth_band = depths.as_mut().and_then(|bands| bands[i].take());
            (color_band, depth_band, band_rows)
        })
        .filter(|piece| !piece.2.is_empty())
        .collect();
    let total = pieces
        .into_par_iter()
        .map(|(mut color_band, mut depth_band, band_rows)| {
            let mut stats = FillStats::default();
            for &triangle in triangles {
                fill_triangle(color_band.as_mut(), depth_band.as_mut(), band_rows.clone(), triangle, state, &mut stats);
            }
            stats
        })
        .reduce(FillStats::default, |mut all, stats| {
            all.add(stats);
            all
        });
    stats.add(total);
}

fn fixed(c: f32) -> i64 {
    (c * 16.0).round() as i64
}

#[derive(Debug, Clone, Copy)]
struct Edge {
    x: i64,
    y: i64,
    dx: i64,
    dy: i64,
    owns_ties: bool,
}

impl Edge {
    fn new(from: &Screen, to: &Screen) -> Edge {
        let (x, y) = (fixed(from.x), fixed(from.y));
        let (dx, dy) = (fixed(to.x) - x, fixed(to.y) - y);
        Edge { x, y, dx, dy, owns_ties: dy < 0 || (dy == 0 && dx > 0) }
    }

    #[inline]
    fn at(&self, px: i64, py: i64) -> i64 {
        self.dx * (py - self.y) - self.dy * (px - self.x)
    }

    #[inline]
    fn covers(&self, value: i64) -> bool {
        value > 0 || (value == 0 && self.owns_ties)
    }
}

pub fn draw<M: GpuMemory>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    fixed_attributes: &[Vec4; 16],
    memory: &mut M,
    resources: &mut Resources,
    indexed: bool,
    handed: Option<(Handed, &VecDeque<Option<Handed>>)>,
) -> u32 {
    let vertex_count = registers[REG_VERTEX_COUNT];
    if vertex_count == 0 || vertex_count > 0x1_0000 {
        return 0;
    }

    if let Some((handed, ahead)) = handed.filter(|(handed, _)| handed.holds(registers, vertex_shader, geometry_shader, fixed_attributes, memory.writes())) {
        match handed.take(ahead) {
            Some(Some(prepared)) => {
                rasterize(registers, memory, resources, Vertices::Prepared(&prepared));
                return vertex_count;
            }
            Some(None) => return vertex_count,
            None => {}
        }
    }

    let attribute_base = loc_register(registers, REG_ATTRIBUTE_BASE);

    let mut scratch = resources.scratch.take().unwrap_or_default();
    read_indices(registers, memory, &mut scratch, indexed);
    let plan = scratch.plans.update(registers, fixed_attributes);
    log::trace!(
        "array draw: {vertex_count} vertices from 0x{attribute_base:08X}, indexed {indexed}, formats \
         0x{:08X}{:08X}, arrays {:?}",
        registers[REG_ATTRIBUTE_FORMAT_HIGH],
        registers[REG_ATTRIBUTE_FORMAT_LOW],
        plan.loaders.iter().map(|l| (l.offset, l.stride, l.size)).collect::<Vec<_>>(),
    );
    #[cfg(feature = "vulkan")]
    if resources.hardware.as_ref().is_some_and(|hardware| hardware.shades()) && registers[REG_GEOSTAGE_CONFIG] & 0x3 != 2 {
        let index_short = registers[REG_INDEX_ARRAY] & 0x8000_0000 != 0;
        let first_vertex = registers[REG_VERTEX_OFFSET];
        let (first, span) = if indexed {
            let (low, high) = if index_short {
                let halves = scratch.bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b));
                let (low, high) = halves.fold((u16::MAX, 0), |(low, high), index| (low.min(index), high.max(index)));
                (low as u32, high as u32)
            } else {
                let (low, high) = scratch.bytes.iter().fold((u8::MAX, 0), |(low, high), &index| (low.min(index), high.max(index)));
                (low as u32, high as u32)
            };
            (low, high - low + 1)
        } else {
            (first_vertex, vertex_count)
        };
        if raw_inputs(plan, memory, attribute_base, first, span, &mut scratch.raw) {
            let order = match indexed {
                true => hardware::RawOrder::Indexed { bytes: &scratch.bytes, short: index_short, first },
                false => hardware::RawOrder::InARow(vertex_count as usize),
            };
            let vertices = Vertices::Raw { vertex_shader, raw: &scratch.raw, order };
            if rasterize(registers, memory, resources, vertices).is_some() {
                resources.scratch = Some(scratch);
                return vertex_count;
            }
        }
    }
    fetch(registers, memory, &mut scratch, indexed);
    let order = indexed.then_some(&scratch.order[..]);
    let vertices = Vertices::Unshaded { vertex_shader, geometry_shader, inputs: &scratch.inputs, order };
    rasterize(registers, memory, resources, vertices);
    resources.scratch = Some(scratch);
    vertex_count
}

fn read_indices<M: GpuMemory>(registers: &[u32], memory: &mut M, scratch: &mut Scratch, indexed: bool) {
    if !indexed {
        return;
    }
    let attribute_base = loc_register(registers, REG_ATTRIBUTE_BASE);
    let index_config = registers[REG_INDEX_ARRAY];
    let index_short = index_config & 0x8000_0000 != 0;
    let index_base = memory.translate(attribute_base + (index_config & 0x0FFF_FFFF));
    let size = if index_short { 2 } else { 1 };
    let len = (registers[REG_VERTEX_COUNT] * size) as usize;
    let bytes = &mut scratch.bytes;
    bytes.clear();
    match memory.slice(index_base, len) {
        Some(slice) => bytes.extend_from_slice(slice),
        None => {
            bytes.resize(len, 0);
            memory.read(index_base, bytes);
        }
    }
}

fn fetch<M: GpuMemory>(registers: &[u32], memory: &mut M, scratch: &mut Scratch, indexed: bool) {
    let vertex_count = registers[REG_VERTEX_COUNT];
    if indexed {
        let Scratch { bytes, names, unique, order, .. } = scratch;
        if registers[REG_INDEX_ARRAY] & 0x8000_0000 != 0 {
            names.unique(bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b) as u32), unique, order);
        } else {
            names.unique(bytes.iter().map(|&b| b as u32), unique, order);
        }
    } else {
        let first_vertex = registers[REG_VERTEX_OFFSET];
        scratch.unique.clear();
        scratch.unique.extend((0..vertex_count).map(|i| first_vertex + i));
    }
    let attribute_base = loc_register(registers, REG_ATTRIBUTE_BASE);
    scratch.plans.current().fetch_all(memory, attribute_base, &scratch.unique, &mut scratch.inputs);
}

pub fn draw_immediate<M: GpuMemory>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    memory: &mut M,
    resources: &mut Resources,
    vertices: &[[Vec4; 16]],
) -> u32 {
    let count = ((registers[REG_VS_ATTRIBUTE_COUNT] & 0xF) + 1) as usize;
    log::trace!("immediate draw: {} vertices of {count} attributes", vertices.len());
    let inputs: Vec<_> = vertices
        .iter()
        .map(|attributes| map_inputs(registers, REG_VS_BLOCK, &attributes[..count]))
        .collect();
    let vertices = Vertices::Unshaded { vertex_shader, geometry_shader, inputs: &inputs, order: None };
    rasterize(registers, memory, resources, vertices).unwrap_or(0)
}

#[cfg(feature = "vulkan")]
fn raw_inputs<M: GpuMemory>(
    plan: &InputPlan,
    memory: &mut M,
    base: u32,
    first: u32,
    span: u32,
    raw: &mut hardware::RawInputs,
) -> bool {
    const LIMIT: u64 = 4 << 20;
    raw.arrays.clear();
    raw.fields = [None; shader::INPUT_REGISTERS];
    raw.defaults = plan.template;
    let mut total = 0u64;
    for loader in &plan.loaders {
        let start = base.wrapping_add(loader.offset).wrapping_add(first.wrapping_mul(loader.stride));
        let len = (span - 1) * loader.stride + loader.size;
        total += len as u64;
        if total > LIMIT {
            return false;
        }
        let addr = memory.translate(start);
        if memory.slice(addr, len as usize).is_none() {
            return false;
        }
        for field in &loader.fields {
            raw.defaults[field.register] = [0.0, 0.0, 0.0, 1.0];
            raw.fields[field.register] = Some(hardware::RawField {
                array: raw.arrays.len(),
                stride: loader.stride,
                offset: field.offset,
                ty: field.ty,
                count: field.count,
            });
        }
        raw.arrays.push((addr, len));
    }
    true
}

fn assemble_into(topology: u32, count: usize, vertex: impl Fn(usize) -> u32, indices: &mut Vec<u32>) {
    indices.clear();
    if !matches!(topology, 1 | 2) {
        indices.extend((0..count / 3 * 3).map(vertex));
        return;
    }
    indices.resize(count.saturating_sub(2) * 3, 0);
    let triangles = indices.as_chunks_mut::<3>().0;
    if topology == 1 {
        for (i, triangle) in (2..count).zip(triangles) {
            *triangle = match i % 2 {
                0 => [vertex(i - 2), vertex(i - 1), vertex(i)],
                _ => [vertex(i - 1), vertex(i - 2), vertex(i)],
            };
        }
    } else {
        for (i, triangle) in (2..count).zip(triangles) {
            *triangle = [vertex(0), vertex(i - 1), vertex(i)];
        }
    }
}

#[cfg(feature = "vulkan")]
fn primitives<'a>(
    topology: u32,
    count: usize,
    raw: Option<hardware::RawOrder<'a>>,
    order: Option<&[u32]>,
    assembled: &'a mut Vec<u32>,
) -> hardware::Primitives<'a> {
    use hardware::RawOrder;
    match raw {
        Some(order) if topology != 2 => return hardware::Primitives::Raw { strip: topology == 1, order },
        Some(RawOrder::InARow(_)) => assemble_into(topology, count, |i| i as u32, assembled),
        Some(RawOrder::Indexed { bytes, short: true, first }) => {
            let halves = &bytes.as_chunks::<2>().0[..count];
            assemble_into(topology, count, |i| u16::from_le_bytes(halves[i]) as u32 - first, assembled);
        }
        Some(RawOrder::Indexed { bytes, short: false, first }) => {
            let bytes = &bytes[..count];
            assemble_into(topology, count, |i| bytes[i] as u32 - first, assembled);
        }
        None => assemble_into(topology, count, |i| order.map_or(i as u32, |order| order[i]), assembled),
    }
    hardware::Primitives::Triangles(assembled)
}

#[cfg(test)]
fn assemble(topology: u32, count: usize) -> Vec<(usize, usize, usize)> {
    match topology {
        1 => (2..count).map(|i| if i % 2 == 0 { (i - 2, i - 1, i) } else { (i - 1, i - 2, i) }).collect(),
        2 => (2..count).map(|i| (0, i - 1, i)).collect(),
        _ => (0..count / 3).map(|t| (t * 3, t * 3 + 1, t * 3 + 2)).collect(),
    }
}

fn rasterize<M: GpuMemory>(registers: &[u32], memory: &mut M, resources: &mut Resources, vertices: Vertices) -> Option<u32> {
    let vertex_count = vertices.len();
    let Some(viewport) = viewport(registers) else {
        return Some(0);
    };
    let (viewport_x, viewport_y, viewport_width, viewport_height) = viewport;

    let color_buffer_raw = loc_register(registers, REG_COLOR_BUFFER_ADDRESS);
    let target_addr = memory.translate(color_buffer_raw);
    let target_format = ColorFormat::from_color_buffer((registers[REG_COLOR_BUFFER_FORMAT] >> 16) & 7);
    let viewport_right = (viewport_x + viewport_width).round() as i32;
    let viewport_top = (viewport_y + viewport_height).round() as i32;
    let (buffer_width, buffer_height) = buffer_size(registers, viewport);
    let (target_width, target_height) = (buffer_width, buffer_height);
    let (bottom, top) = ((viewport_y.round() as i32).max(0), viewport_top.min(buffer_height as i32));
    let (bottom, top) = match upside_down(registers) {
        true => (buffer_height as i32 - top, buffer_height as i32 - bottom),
        false => (bottom, top),
    };

    if log::log_enabled!(log::Level::Trace) {
        log::trace!(
            "draw: {vertex_count} vertices, topology reg 0x{:X}, viewport \
             {viewport_width}x{viewport_height} @({viewport_x},{viewport_y}), color buffer raw \
             0x{color_buffer_raw:08X} -> 0x{target_addr:08X} {target_format:?}, \
             texture0_addr=0x{:08X} texture0_config=0x{:08X} texture0_format=0x{:X}",
            registers[REG_PRIMITIVE_CONFIG],
            registers[REG_TEXTURE0_ADDRESS],
            registers[REG_TEXTURE_CONFIG],
            registers[REG_TEXTURE0_FORMAT],
        );
    }

    let color_writable = registers[REG_COLOR_BUFFER_WRITE] != 0;
    let color_mask = registers[REG_DEPTH_COLOR_MASK] >> 8;
    let mut drawn: [Option<DrawnTexture>; 3] = [None; 3];
    let mut past = [false; 3];
    #[cfg(feature = "vulkan")]
    if let Some(hardware) = resources.hardware.as_mut() {
        for (unit, drawn) in drawn.iter_mut().enumerate() {
            let one_size = |texture: &DrawnTexture| level_count(registers, TEXTURE_UNIT_BASES[unit], texture.width, texture.height) == 1;
            *drawn = drawn_texture(registers, memory, unit)
                .filter(|texture| hardware.holds(texture) || (one_size(texture) && hardware.holds_unchanged(memory, texture)));
            if let Some(texture) = drawn {
                past[unit] = !hardware.covers(texture);
                continue;
            }
            if let Some((addr, len)) = texture_range(registers, memory, unit) {
                if let Err(error) = hardware.prepare_read(memory, addr, len) {
                    log::error!("the GPU could not write back a buffer, {error}");
                }
            }
        }
    }
    let textures: [Option<BoundTexture>; 3] =
        std::array::from_fn(|unit| bind_texture(registers, memory, &mut resources.textures, unit, drawn[unit], past[unit]));
    let tex_env = resources.tex_env.read(registers);
    let lighting = if tex_env.reads_lighting() { resources.lighting.read(registers) } else { None };
    let state = DrawState {
        target: ColorTarget {
            addr: target_addr,
            left: (viewport_x.round() as i32).max(0),
            bottom,
            right: viewport_right.min(buffer_width as i32),
            top,
            buffer_width,
            buffer_height,
            format: target_format,
            write: std::array::from_fn(|channel| color_writable && color_mask & (1 << channel) != 0),
        },
        depth_map: DepthMap::read(registers),
        depth_stencil: DepthStencil::read(registers, memory),
        tex_env,
        alpha_test: AlphaTest::read(registers),
        blend: crate::blend::Blend::read(registers),
        logic_op: crate::blend::LogicOp::read(registers),
        textures: &textures,
        texture2_uses_coord1: registers[REG_TEXTURE_CONFIG] & (1 << 13) != 0,
        texture0_projected: projected(registers),
        lighting,
        tables: &resources.light_tables,
        proctex: crate::proctex::ProcTex::read(registers, &resources.proctex_tables),
        proctex_tables: &resources.proctex_tables,
        fog: crate::fog::Fog::read(registers, &resources.fog_table),
        fog_table: &resources.fog_table,
    };
    let pixels = buffer_width * buffer_height;
    resources.textures.wrote(target_addr, pixels * target_format.bytes_per_pixel() as u32);
    if let Some(depth) = &state.depth_stencil {
        resources.textures.wrote(depth.addr, pixels * depth.bytes);
    }

    #[cfg(feature = "vulkan")]
    if let Some(hardware) = resources.hardware.as_mut() {
        let target = &state.target;
        let whole = target.buffer_width.is_multiple_of(8) && target.buffer_height.is_multiple_of(8);
        let unshaded = match vertices {
            Vertices::Unshaded { vertex_shader, inputs, order, .. } => {
                Some((vertex_shader, hardware::Inputs::Decoded(inputs), order, None))
            }
            Vertices::Raw { vertex_shader, raw, order } => Some((vertex_shader, hardware::Inputs::Raw(raw), None, Some(order))),
            Vertices::Shaded(_) | Vertices::Prepared(_) => None,
        };
        if let Some((unit, inputs, order, raw)) = unshaded.filter(|_| hardware.shades() && whole && registers[REG_GEOSTAGE_CONFIG] & 0x3 != 2) {
            let topology = (registers[REG_PRIMITIVE_CONFIG] >> 8) & 0x3;
            let cull_mode = registers[REG_FACE_CULLING] & 0x3;
            let mut assembled = std::mem::take(&mut resources.triangles);
            let primitives = primitives(topology, vertex_count, raw, order, &mut assembled);
            let shading = hardware::Shading {
                unit,
                inputs,
                primitives,
                semantics: resources.semantics.get(registers),
                viewport,
                narrows: narrows(registers, viewport, resources.view),
                cull: cull_mode,
            };
            let drawn = hardware.draw(memory, &state.hardware(registers, hardware::Geometry::Shaded(&shading)));
            let triangles = primitives.triangles() as u32;
            resources.triangles = assembled;
            match drawn {
                Ok(()) => return Some(triangles),
                Err(error) => log::error!("the GPU could not shade, {error}, shading on the CPU"),
            }
        }
    }
    let mut lent;
    #[cfg_attr(not(feature = "vulkan"), allow(unused_variables))]
    let (shaded, order, placement) = match vertices {
        Vertices::Prepared(prepared) => (&prepared.shaded, prepared.order(), &prepared.placement),
        Vertices::Shaded(shaded) => {
            lent = Lent(SPARE.take(shaded.count));
            let Prepared { placement, placing, .. } = &mut *lent;
            place(registers, shaded, None, viewport, resources.view, placement, placing);
            (shaded, None, &*placement)
        }
        Vertices::Unshaded { vertex_shader, geometry_shader, inputs, order } => {
            lent = Lent(SPARE.take(inputs.len()));
            let Prepared { shaded, placement, placing, .. } = &mut *lent;
            let order = process_vertices(registers, vertex_shader, geometry_shader, Source::Inputs(inputs), order, PARALLEL_VERTICES, shaded);
            place(registers, shaded, order, viewport, resources.view, placement, placing);
            (&*shaded, order, &*placement)
        }
        #[cfg(feature = "vulkan")]
        Vertices::Raw { .. } => return None,
    };
    let (placed, indices) = (&placement.placed, &placement.indices);
    let (triangle_count, clipped_away, culled) = (placement.triangles, placement.clipped_away, placement.culled);
    let mut stats = FillStats::default();

    #[cfg(feature = "vulkan")]
    if let Some(hardware) = resources.hardware.as_mut() {
        let target = &state.target;
        if target.buffer_width.is_multiple_of(8) && target.buffer_height.is_multiple_of(8) {
            let geometry = hardware::Geometry::Placed { vertices: placed, indices };
            match hardware.draw(memory, &state.hardware(registers, geometry)) {
                Ok(()) => return Some(triangle_count as u32),
                Err(error) => log::error!("the GPU could not draw, {error}, drawing in software"),
            }
        }
        if hardware.pass == Pass::Twin {
            return Some(0);
        }
        if let Err(error) = hardware.flush(memory) {
            log::error!("the GPU could not write back its buffers, {error}");
        }
        if drawn.iter().any(Option::is_some) {
            let hardware = resources.hardware.take();
            let at = |i: usize| order.map_or(i, |order| order[i] as usize);
            let in_order: Shaded = (0..order.map_or(shaded.count, <[u32]>::len)).map(|i| shaded.vertex(at(i))).collect();
            let drawn = rasterize(registers, memory, resources, Vertices::Shaded(&in_order));
            resources.hardware = hardware;
            return drawn;
        }
    }

    let triangles: Vec<[Screen; 3]> =
        indices.as_chunks::<3>().0.iter().map(|&[a, b, c]| [placed[a as usize], placed[b as usize], placed[c as usize]]).collect();
    let target = &state.target;
    let low = triangles.iter().map(|t| t.iter().map(|v| v.y).fold(f32::MAX, f32::min).floor() as i32).min();
    let high = triangles.iter().map(|t| t.iter().map(|v| v.y).fold(f32::MIN, f32::max).ceil() as i32).max();
    if let (Some(low), Some(high)) = (low, high) {
        let (low, high) = (low.max(target.bottom), high.min(target.top));
        if low < high {
            let rows = (target.buffer_height - high as u32)..(target.buffer_height - low as u32);
            let (width, height) = (target.buffer_width, target.buffer_height);
            let bpp = target.format.bytes_per_pixel() as u32;
            let mut color = target
                .write
                .iter()
                .any(|&w| w)
                .then(|| Surface::load(memory, target.addr, bpp, width, height, rows.clone()));
            let mut depth = state
                .depth_stencil
                .as_ref()
                .map(|buffer| Surface::load(memory, buffer.addr, buffer.bytes, width, height, rows.clone()));
            fill(&mut color, &mut depth, &triangles, low..high, &state, &mut stats);
            if let Some(color) = color.as_ref().filter(|_| stats.written > 0) {
                color.store(memory);
            }
            if let (Some(depth), Some(buffer)) = (&depth, &state.depth_stencil) {
                if buffer.write_depth || buffer.write_stencil {
                    depth.store(memory);
                }
            }
        }
    }

    if log::log_enabled!(log::Level::Trace) {
        let first = (shaded.count > 0).then(|| shaded.vertex(0));
        let first_screen = first.and_then(|v| to_screen(&v, viewport));
        log::trace!(
            "draw result: {vertex_count} verts, {triangle_count} tris ({clipped_away} clipped \
             away, {culled} culled), {} pixels written ({} failed depth, {} failed stencil, {} failed alpha), \
             target 0x{target_addr:08X} {target_width}x{target_height} {target_format:?}, \
             texture={} first vertex clip={:?} screen(x,y,inv_w)={first_screen:?}, depth/color \
             mask 0x{:08X}, color op 0x{:08X}, blend 0x{:08X}, depth map {:?}, tev0 {:08X?}, \
             tev1 {:08X?}, tev buffer 0x{:08X}",
            stats.written,
            stats.depth_failed,
            stats.stencil_failed,
            stats.alpha_failed,
            textures[0].is_some(),
            first.map(|v| v.clip),
            registers[REG_DEPTH_COLOR_MASK],
            registers[REG_COLOR_OPERATION],
            registers[REG_BLEND_FUNC],
            state.depth_map,
            &registers[0x0C0..0x0C5],
            &registers[0x0C8..0x0CD],
            registers[0x0E0],
        );
    }

    Some(stats.written)
}

#[cfg(test)]
mod tests {
    #[test]
    fn threaded_pack_lookup_finds_the_same_picture() {
        let data: Vec<u8> = (0..256).map(|i| (i * 7 % 251) as u8).collect();
        let key = (0, TextureFormat::Rgba8, 8, 8, 1);
        let pack = Some(crate::pack::pack_for(&data, TextureFormat::Rgba8, 8, 8));
        let texels: Arc<[[u8; 4]]> = vec![[0; 4]; 64].into();
        let direct = found(&lookup(&pack, false, &mut Vec::new(), &data, &texels, key)).map(|m| m.hash());
        assert!(direct.is_some());
        let threaded = lookup(&pack, true, &mut Vec::new(), &data, &texels, key);
        let start = std::time::Instant::now();
        while threaded.get().is_none() && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert_eq!(found(&threaded).map(|m| m.hash()), direct);
    }

    use super::*;
    use std::collections::HashMap;

    fn picked_vertex(map: &OutputMap, attributes: &[Vec4; 16]) -> Vertex {
        let get = |slot: (usize, usize)| attributes[slot.0][slot.1];
        let color_or = |slot: Option<(usize, usize)>| slot.map_or(1.0, get);
        Vertex {
            clip: map.position.map(get),
            color: map.color.map(color_or),
            texcoords: map.texcoords.map(|set| [set[0].map_or(0.0, get), set[1].map_or(0.0, get)]),
            quaternion: map.quaternion.map(|slot| slot.map_or(0.0, get)),
            view: map.view.map(|slot| slot.map_or(0.0, get)),
            texcoord0_w: map.texcoord0_w.map_or(1.0, get),
        }
    }

    fn vertex_bits(vertex: &Vertex) -> Vec<u32> {
        let texcoords = vertex.texcoords.as_flattened();
        [&vertex.clip[..], &vertex.color, texcoords, &vertex.quaternion, &vertex.view, &[vertex.texcoord0_w]].concat().iter().map(|v| v.to_bits()).collect()
    }

    #[test]
    fn placing_fields_reads_what_each_component_does() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as u32
        };
        for case in 0..20_000 {
            let bytes: Vec<u8> = (0..64).map(|_| next() as u8).collect();
            let mut fields = Vec::new();
            let mut offset = 0u32;
            for register in 0..(1 + next() % 4) as usize {
                let (ty, count) = (next() % 4, 1 + next() % 4);
                let size = component_size(ty);
                offset = offset.next_multiple_of(size);
                fields.push(PlacedField { offset, ty, count, register: register * 3 % shader::INPUT_REGISTERS });
                offset += size * count;
            }
            let loader = LoaderPlan { index: 0, offset: 0, stride: offset, size: offset, reach: offset as usize + FIELD_READ, fields };
            let mut placed = [[f32::from_bits(next()); 4]; shader::INPUT_REGISTERS];
            let mut expected = placed;
            loader.place(&bytes, &mut placed);
            for field in &loader.fields {
                let size = component_size(field.ty) as usize;
                let mut value = [0.0f32, 0.0, 0.0, 1.0];
                for (i, slot) in value.iter_mut().enumerate().take(field.count as usize) {
                    let at = field.offset as usize + i * size;
                    *slot = component(&bytes[at..at + size], field.ty);
                }
                expected[field.register] = value;
            }
            let bits = |input: &[Vec4; shader::INPUT_REGISTERS]| input.as_flattened().iter().map(|v| v.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&placed), bits(&expected), "case {case}");
        }
    }

    #[test]
    fn a_vertex_plan_picks_what_packing_did() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as u32
        };
        let mut registers = vec![0u32; 0x300];
        for case in 0..20_000 {
            registers[REG_SHADER_OUTPUT_TOTAL] = next() % 9;
            for word in &mut registers[REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END] {
                *word = u32::from_le_bytes(std::array::from_fn(|_| [0x1F, (next() % 24) as u8][(next() % 4 != 0) as usize]));
            }
            let mask = match case % 4 {
                0 => 0,
                1 => 0xFFFF,
                _ => next() & 0xFFFF,
            };
            let map = read_output_map(&registers);
            let plan = VertexPlan::new(&map, mask);
            let outputs: [Vec4; shader::OUTPUT_REGISTERS] = std::array::from_fn(|_| {
                std::array::from_fn(|_| match next() % 8 {
                    0 => f32::from_bits(0x7FC0_0000 | next() & 0x3F_FFFF),
                    1 => -0.0,
                    _ => next() as f32 / 1000.0 - 1000.0,
                })
            });
            let expected = picked_vertex(&map, &pack_outputs(&outputs, mask));
            assert_eq!(vertex_bits(&plan.vertex(&outputs)), vertex_bits(&expected), "case {case}, mask 0x{mask:04X}, map {map:?}");
        }
    }

    #[derive(Clone)]
    struct ConsoleMemory {
        flat: Vec<u8>,
        rest: HashMap<u32, u8>,
        whole: bool,
    }

    impl Default for ConsoleMemory {
        fn default() -> ConsoleMemory {
            ConsoleMemory { flat: vec![0; 4 << 20], rest: HashMap::new(), whole: true }
        }
    }

    impl ConsoleMemory {
        fn scattered() -> ConsoleMemory {
            ConsoleMemory { whole: false, ..ConsoleMemory::default() }
        }
    }

    impl GpuMemory for ConsoleMemory {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            for (i, byte) in out.iter_mut().enumerate() {
                let at = addr + i as u32;
                *byte = self.flat.get(at as usize).copied().unwrap_or_else(|| self.rest.get(&at).copied().unwrap_or(0));
            }
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            for (i, &byte) in data.iter().enumerate() {
                let at = addr + i as u32;
                match self.flat.get_mut(at as usize) {
                    Some(flat) => *flat = byte,
                    None => {
                        self.rest.insert(at, byte);
                    }
                }
            }
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            self.slice_mut(addr, len).map(|slice| &*slice)
        }

        fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
            let at = addr as usize;
            if !self.whole || at + len > self.flat.len() {
                return None;
            }
            Some(&mut self.flat[at..at + len])
        }

        fn translate(&self, paddr: u32) -> u32 {
            match paddr {
                0x2000_0000.. => 0x1400_0000 + (paddr - 0x2000_0000),
                0x1800_0000..=0x185F_FFFF => 0x1F00_0000 + (paddr - 0x1800_0000),
                _ => paddr,
            }
        }
    }

    #[test]
    fn a_loader_offset_can_reach_another_memory_region() {
        let mut memory = ConsoleMemory::default();
        for (i, value) in [1.5f32, -2.0, 0.25, 1.0].iter().enumerate() {
            memory.write(0x1400_0100 + i as u32 * 4, &value.to_le_bytes());
        }

        let mut registers = vec![0u32; 0x300];
        registers[REG_ATTRIBUTE_FORMAT_LOW] = 0xF;
        registers[REG_ATTRIBUTE_LOADER] = 0x0800_0100;
        registers[REG_ATTRIBUTE_LOADER + 2] = (1 << 28) | (16 << 16);
        let layout = VertexLayout::read(&registers);

        let input = fetch_vertex(&registers, &mut memory, 0x1800_0000, &layout, &[shader::ZERO; 16], 0);
        assert_eq!(input[0], [1.5, -2.0, 0.25, 1.0]);
    }

    #[test]
    fn a_kept_input_plan_follows_the_draw() {
        let mut memory = ConsoleMemory::default();
        for (i, value) in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0].iter().enumerate() {
            memory.write(0x1400_0100 + i as u32 * 4, &value.to_le_bytes());
        }
        let mut registers = vec![0u32; 0x300];
        registers[REG_ATTRIBUTE_FORMAT_LOW] = 0xF;
        registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 17;
        registers[REG_ATTRIBUTE_LOADER] = 0x100;
        registers[REG_ATTRIBUTE_LOADER + 2] = (1 << 28) | (16 << 16);
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 1;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x10;
        let mut fixed = [shader::ZERO; 16];
        fixed[1] = [0.5; 4];

        let mut plans = Plans::default();
        let plan = plans.update(&registers, &fixed);
        assert_eq!(plan.fetch(&mut memory, 0x2000_0000, 0)[..2], [[1.0, 2.0, 3.0, 4.0], [0.5; 4]]);

        registers[REG_ATTRIBUTE_LOADER] = 0x110;
        fixed[1] = [0.25; 4];
        let plan = plans.update(&registers, &fixed);
        assert_eq!(plan.fetch(&mut memory, 0x2000_0000, 0)[..2], [[5.0, 6.0, 7.0, 8.0], [0.25; 4]]);
        assert_eq!(plans.keys.len(), 1);

        registers[REG_ATTRIBUTE_FORMAT_LOW] = 0x7;
        let plan = plans.update(&registers, &fixed);
        assert_eq!(plan.fetch(&mut memory, 0x2000_0000, 0)[0], [5.0, 6.0, 0.0, 1.0]);
        assert_eq!(plans.keys.len(), 2);
    }

    const COLOR: u32 = 0x1000;
    const DEPTH: u32 = 0x3000;

    pub(super) fn float24(value: f32) -> u32 {
        if value == 0.0 {
            return 0;
        }
        let bits = value.to_bits();
        let exponent = ((bits >> 23) & 0xFF) + 63 - 127;
        ((bits >> 31) << 23) | (exponent << 16) | ((bits >> 7) & 0xFFFF)
    }

    fn rasterize_shaded<M: GpuMemory>(registers: &[u32], memory: &mut M, resources: &mut Resources, shaded: &[Vertex]) -> u32 {
        rasterize(registers, memory, resources, Vertices::Shaded(&shaded.iter().copied().collect())).unwrap_or(0)
    }

    pub(super) fn target_registers() -> Vec<u32> {
        let mut registers = vec![0u32; 0x300];
        registers[REG_VIEWPORT_WIDTH] = float24(4.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(4.0);
        registers[REG_COLOR_BUFFER_ADDRESS] = COLOR >> 3;
        registers[REG_DEPTH_BUFFER_ADDRESS] = DEPTH >> 3;
        registers[REG_DEPTH_BUFFER_FORMAT] = 3;
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (7 << 12) | 1 << 24;
        registers[REG_COLOR_BUFFER_WRITE] = 0xF;
        registers[REG_DEPTH_STENCIL_WRITE] = 0x3;
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8;
        registers[REG_LOGIC_OP] = 3;
        registers
    }

    fn cover(z: f32, color: Vec4) -> Vec<Vertex> {
        [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]
            .into_iter()
            .map(|[x, y]| Vertex { clip: [x, y, z, 1.0], color, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 })
            .collect()
    }

    #[test]
    fn fixed_geometry_runs_once_per_primitive_over_uniforms() {
        let mut registers = target_registers();
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_TOTAL] = 1;
        registers[REG_GS_CONFIG] = 2 | 2 << 8;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mov = |destination: u32, uniform: u32| 0x13 << 26 | destination << 21 | (0x20 + uniform) << 12;
        let setemit = |vertex: u32, completes: u32| 0x2B << 26 | vertex << 24 | completes << 23;
        let mut program = Vec::new();
        for vertex in 0..3 {
            program.extend([setemit(vertex, (vertex == 2) as u32), mov(0, vertex * 2), mov(1, vertex * 2 + 1), 0x2A << 26]);
        }
        program.push(0x22 << 26);
        unit.program[..program.len()].copy_from_slice(&program);
        unit.prepare();

        let vertex_outputs = (0..3u32).map(|vertex| {
            let mut outputs = [shader::ZERO; 16];
            outputs[0] = [vertex as f32, 1.0, 0.5, 1.0];
            outputs[1] = [0.0, vertex as f32 / 4.0, 1.0, 1.0];
            outputs
        });
        let map = read_output_map(&registers);
        let vertices = fixed_geometry(&registers, &unit, &map, vertex_outputs);
        assert_eq!(vertices.len(), 3, "one triangle");
        for (index, vertex) in vertices.iter().enumerate() {
            assert_eq!(vertex.clip, [index as f32, 1.0, 0.5, 1.0], "position {index}");
            assert_eq!(vertex.color, [0.0, index as f32 / 4.0, 1.0, 1.0], "color {index}");
        }
    }

    fn pixels(memory: &mut ConsoleMemory) -> Vec<[u8; 4]> {
        (0..64)
            .map(|i| {
                let mut raw = [0u8; 4];
                memory.read(COLOR + i * 4, &mut raw);
                ColorFormat::Rgba8.decode(&raw)
            })
            .collect()
    }

    const RED: Vec4 = [1.0, 0.0, 0.0, 1.0];
    const GREEN: Vec4 = [0.0, 1.0, 0.0, 1.0];
    const BLUE: Vec4 = [0.0, 0.0, 1.0, 1.0];

    #[test]
    fn reversed_depth_keeps_the_nearer_surface() {
        let mut registers = target_registers();
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_DEPTHMAP_ENABLE] = 1;
        registers[REG_DEPTH_COLOR_MASK] |= 1 | (6 << 4) | (1 << 12);

        let mut memory = ConsoleMemory::default();
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.2, RED));
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.8, GREEN));
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.3, BLUE));
        assert!(pixels(&mut memory).iter().all(|&p| p == [0, 255, 0, 255]));
    }

    #[test]
    fn the_stencil_test_masks_pixels() {
        let mut registers = target_registers();
        registers[REG_STENCIL_TEST] = 1 | (2 << 4) | (0xFF << 8) | (1 << 16) | (0xFF << 24);
        let mut memory = ConsoleMemory::default();
        for sample in 0..32 {
            memory.write(DEPTH + sample * 4 + 3, &[1]);
        }
        let written = rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.5, RED));
        assert_eq!(written, 32);
    }

    #[test]
    fn the_stencil_changes_with_its_test_off() {
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let triangle = [vertex(-1.0, -1.0), vertex(1.1, -1.0), vertex(-1.0, 1.1)];
        let mut alone = ConsoleMemory::default();
        rasterize_shaded(&target_registers(), &mut alone, &mut Resources::default(), &triangle);
        let expected = pixels(&mut alone);
        assert!(expected.contains(&[0; 4]) && expected.contains(&[255, 0, 0, 255]));

        #[cfg_attr(not(feature = "vulkan"), allow(unused_mut))]
        let mut renderers = vec![("the CPU", Resources::default())];
        #[cfg(feature = "vulkan")]
        if let Ok(hardware) = hardware::Hardware::new() {
            renderers.push(("the GPU", Resources { hardware: Some(hardware), ..Default::default() }));
        }
        for (renderer, mut resources) in renderers {
            let mut memory = ConsoleMemory::default();
            let mut marking = target_registers();
            marking[REG_DEPTH_COLOR_MASK] = 0;
            marking[REG_STENCIL_TEST] = (1 << 4) | (0xFF << 8) | (1 << 16);
            marking[REG_STENCIL_OP] = 2 << 8;
            rasterize_shaded(&marking, &mut memory, &mut resources, &triangle);
            let mut testing = target_registers();
            testing[REG_STENCIL_TEST] = 1 | (2 << 4) | (1 << 16) | (0xFF << 24);
            rasterize_shaded(&testing, &mut memory, &mut resources, &cover(-0.5, RED));
            #[cfg(feature = "vulkan")]
            if let Some(hardware) = resources.hardware.as_mut() {
                hardware.flush(&mut memory).unwrap();
            }
            assert_eq!(pixels(&mut memory), expected, "{renderer}");
        }
    }

    #[test]
    fn a_buffer_upside_down_has_the_drawing_turned_over() {
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let triangle = [vertex(-1.0, -1.0), vertex(0.5, -1.0), vertex(-1.0, 0.25)];
        let drawn = |flag: u32, cull: u32| {
            let mut registers = target_registers();
            registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (7 << 12) | flag;
            registers[REG_FACE_CULLING] = cull;
            let mut memory = ConsoleMemory::default();
            rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &triangle);
            let pixels = pixels(&mut memory);
            let rows: Vec<Vec<bool>> =
                (0..8).map(|row| (0..8).map(|x| pixels[(crate::format::morton_offset(x, row, 8, 4) / 4) as usize] != [0; 4]).collect()).collect();
            rows
        };
        let upright = drawn(1 << 24, 0);
        assert!(upright.iter().flatten().filter(|&&on| on).count() > 8, "too little drawn to tell");
        assert!(upright[7].iter().any(|&on| on) && !upright[0].iter().any(|&on| on), "drawn at the bottom of the window");
        let turned: Vec<Vec<bool>> = upright.iter().rev().cloned().collect();
        assert_eq!(drawn(0, 0), turned);
        assert_eq!(drawn(1 << 24, 2), upright);
        assert_eq!(drawn(0, 2), turned);
        assert!(drawn(1 << 24, 1).iter().flatten().all(|&on| !on));
        assert!(drawn(0, 1).iter().flatten().all(|&on| !on));
    }

    #[test]
    fn a_triangle_crossing_the_camera_is_clipped_not_dropped() {
        let registers = target_registers();
        let mut memory = ConsoleMemory::default();
        let vertex = |clip: Vec4| Vertex { clip, color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let triangle = [
            vertex([-1.0, -1.0, -0.5, 1.0]),
            vertex([1.0, -1.0, -0.5, 1.0]),
            vertex([0.0, 2.0, 0.5, -1.0]),
        ];
        let written = rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &triangle);
        assert_eq!(written, 64);
    }

    #[test]
    fn the_color_mask_keeps_channels_it_does_not_write() {
        let mut registers = target_registers();
        registers[REG_DEPTH_COLOR_MASK] = 1 << 8;
        let mut memory = ConsoleMemory::default();
        for i in 0..64 {
            let mut raw = [0u8; 4];
            ColorFormat::Rgba8.encode([10, 20, 30, 40], &mut raw);
            memory.write(COLOR + i * 4, &raw);
        }
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.5, [1.0, 1.0, 1.0, 1.0]));
        assert!(pixels(&mut memory).iter().all(|&p| p == [255, 20, 30, 40]));
    }

    #[test]
    fn a_quad_covers_every_pixel_once() {
        let registers = target_registers();
        let mut memory = ConsoleMemory::default();
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let quad = [
            vertex(-1.0, -1.0),
            vertex(1.0, -1.0),
            vertex(1.0, 1.0),
            vertex(-1.0, -1.0),
            vertex(1.0, 1.0),
            vertex(-1.0, 1.0),
        ];
        assert_eq!(rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &quad), 64);
    }

    #[test]
    fn a_big_draw_split_over_threads_covers_every_pixel_once() {
        const BIG_COLOR: u32 = 0x10_0000;
        const BIG_DEPTH: u32 = 0x20_0000;
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(128.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(128.0);
        registers[REG_COLOR_BUFFER_ADDRESS] = BIG_COLOR >> 3;
        registers[REG_DEPTH_BUFFER_ADDRESS] = BIG_DEPTH >> 3;
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 256 | (255 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let quad = [
            vertex(-1.0, -1.0),
            vertex(1.0, -1.0),
            vertex(1.0, 1.0),
            vertex(-1.0, -1.0),
            vertex(1.0, 1.0),
            vertex(-1.0, 1.0),
        ];
        assert_eq!(rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &quad), 256 * 256);
        for i in 0..256 * 256 {
            let mut raw = [0u8; 4];
            memory.read(BIG_COLOR + i * 4, &mut raw);
            assert_eq!(ColorFormat::Rgba8.decode(&raw), [255, 0, 0, 255], "pixel {i}");
        }
    }

    #[test]
    fn face_culling_keeps_one_winding() {
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let triangle = [vertex(-1.0, -1.0), vertex(3.0, -1.0), vertex(-1.0, 3.0)];
        for (mode, expected) in [(0, 64), (1, 0), (2, 64)] {
            let mut registers = target_registers();
            registers[REG_FACE_CULLING] = mode;
            let mut memory = ConsoleMemory::default();
            assert_eq!(rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &triangle), expected, "mode {mode}");
        }
    }

    #[test]
    fn a_viewport_offset_places_the_image_from_the_bottom() {
        let mut registers = target_registers();
        registers[REG_VIEWPORT_HEIGHT] = float24(2.0);
        registers[REG_VIEWPORT_XY] = 4 << 16;
        let mut memory = ConsoleMemory::default();
        assert_eq!(rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.5, RED)), 32);
        for row in 0..8 {
            for x in 0..8 {
                let index = crate::format::morton_offset(x, row, 8, 1);
                let mut raw = [0u8; 4];
                memory.read(COLOR + index * 4, &mut raw);
                let red = ColorFormat::Rgba8.decode(&raw) == [255, 0, 0, 255];
                assert_eq!(red, row < 4, "row {row}, column {x}");
            }
        }
    }

    #[test]
    fn clamp_to_border_reads_the_border_color() {
        let texture = |wrap: Wrap| BoundTexture {
            drawn: None,
            texels: vec![[0xFF; 4]; 8 * 8].into(),
            linear: false,
            wrap_s: wrap,
            wrap_t: wrap,
            width: 8,
            height: 8,
            border: RED,
            replacement: None,
            levels: 1,
            lod: Lod::default(),
            lookup: false,
        };
        let white = [1.0; 4];
        assert_eq!(texture(Wrap::ClampToBorder).texel(0, -1, 3), RED);
        assert_eq!(texture(Wrap::ClampToBorder).texel(0, 3, 8), RED);
        assert_eq!(texture(Wrap::ClampToBorder).texel(0, 3, 3), white);
        assert_eq!(texture(Wrap::ClampToEdge).texel(0, -1, 3), white);
    }

    #[test]
    fn a_minified_texture_samples_its_smaller_sizes() {
        const TEXTURE: u32 = 0x10000;
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();
        let cases = [
            (0, 0, false, [255, 0, 0, 255]),
            (1, 0, false, [0, 255, 0, 255]),
            (1, -102, false, [0, 255, 0, 255]),
            (1, -154, false, [255, 0, 0, 255]),
            (1, -128, true, [127, 127, 0, 255]),
        ];
        #[cfg_attr(not(feature = "vulkan"), allow(unused_mut))]
        let mut renderers = vec![("the CPU", Resources::default())];
        #[cfg(feature = "vulkan")]
        if let Ok(hardware) = hardware::Hardware::new() {
            renderers.push(("the GPU", Resources { hardware: Some(hardware), ..Default::default() }));
        }
        for (renderer, mut resources) in renderers {
            let mut memory = ConsoleMemory::default();
            memory.write(TEXTURE, &[0xFF, 0, 0, 0xFF].repeat(16 * 16));
            memory.write(TEXTURE + 16 * 16 * 4, &[0xFF, 0, 0xFF, 0].repeat(8 * 8));
            for (largest, bias, between, expected) in cases {
                let mut registers = target_registers();
                registers[REG_TEXTURE_CONFIG] = 1;
                registers[REG_TEXTURE0_DIMENSIONS] = 16 | (16 << 16);
                registers[REG_TEXTURE0_ADDRESS] = TEXTURE >> 3;
                registers[REG_TEXTURE0_PARAMETERS] = (between as u32) << 24;
                registers[REG_TEXTURE0_LOD] = largest << 16 | (bias as u32 & 0x1FFF);
                registers[0x0C0] = 0x3 | (0x3 << 16);
                for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
                    registers[stage] = 0xF | (0xF << 16);
                }
                rasterize_shaded(&registers, &mut memory, &mut resources, &quad);
                #[cfg(feature = "vulkan")]
                if let Some(hardware) = resources.hardware.as_mut() {
                    hardware.flush(&mut memory).unwrap();
                }
                for pixel in pixels(&mut memory) {
                    let near = pixel.iter().zip(expected).all(|(&got, want)| got.abs_diff(want) <= 1);
                    assert!(near, "{renderer}, largest level {largest}, bias {bias}: {pixel:?}");
                }
            }
        }
    }

    #[cfg(feature = "vulkan")]
    fn drawn_times(resources: &mut Resources, times: [f32; 2], parameters: u32, levels: u32, texel: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        drawn_channel(resources, times, parameters, levels, 0, texel)
    }

    #[cfg(feature = "vulkan")]
    fn drawn_channel(
        resources: &mut Resources,
        [across, down]: [f32; 2],
        parameters: u32,
        levels: u32,
        operand: u32,
        texel: impl Fn(u32, u32) -> u8,
    ) -> Vec<u8> {
        const TEXTURE: u32 = 0x10_0000;
        const TARGET: u32 = 0x20_0000;
        let mut memory = ConsoleMemory::default();
        let mut size = 64;
        let mut texels: Vec<u8> = (0..size * size).map(|i| texel(i % size, i / size)).collect();
        let mut at = TEXTURE;
        for _ in 0..levels {
            for (i, &value) in texels.iter().enumerate() {
                let i = i as u32;
                memory.write(at + crate::format::morton_offset(i % size, i / size, size, 4), &if operand == 0 { [0xFF, 0, 0, value] } else { [value, 0, 0, 0] });
            }
            at += size * size * 4;
            size /= 2;
            let wide = |x: u32, y: u32| texels[(y * size * 2 + x) as usize] as u32;
            texels = (0..size * size)
                .map(|i| (i % size * 2, i / size * 2))
                .map(|(x, y)| ((wide(x, y) + wide(x + 1, y) + wide(x, y + 1) + wide(x + 1, y + 1)) / 4) as u8)
                .collect();
        }
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(32.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(32.0);
        registers[REG_COLOR_BUFFER_ADDRESS] = TARGET >> 3;
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 64 | (63 << 12) | 1 << 24;
        registers[REG_TEXTURE_CONFIG] = 1;
        registers[REG_TEXTURE0_DIMENSIONS] = 64 | (64 << 16);
        registers[REG_TEXTURE0_ADDRESS] = TEXTURE >> 3;
        registers[REG_TEXTURE0_PARAMETERS] = parameters | 2 << 8 | 2 << 12;
        registers[REG_TEXTURE0_LOD] = (levels - 1) << 16;
        registers[0x0C0] = 0x3 | (0x3 << 16);
        registers[0x0C1] = operand;
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            registers[stage] = 0xF | (0xF << 16);
        }
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0 * across, 0.0], [-1.0, 3.0, 0.0, 2.0 * down]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();
        rasterize_shaded(&registers, &mut memory, resources, &quad);
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.flush(&mut memory).unwrap();
        hardware.refresh_done();
        (0..64 * 64)
            .map(|i| {
                let mut raw = [0; 4];
                memory.read(TARGET + crate::format::morton_offset(i % 64, i / 64, 64, 4), &mut raw);
                ColorFormat::Rgba8.decode(&raw)[0]
            })
            .collect()
    }

    #[cfg(feature = "vulkan")]
    fn contrast(pixels: &[u8]) -> u8 {
        pixels.iter().max().unwrap() - pixels.iter().min().unwrap()
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn anisotropic_filtering_keeps_what_is_not_squeezed() {
        let drawn = |samples: f32, parameters: u32, levels: u32, texel: fn(u32, u32) -> u8| {
            let mut hardware = hardware::Hardware::new().ok()?;
            if hardware.device_anisotropy() < samples {
                return None;
            }
            hardware.anisotropy = samples;
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            Some(drawn_times(&mut resources, [1.0, 8.0], parameters, levels, texel))
        };
        const LINEAR: u32 = 0x2 | 0x4 | 1 << 24;
        let stripes = |x: u32, _: u32| if x & 2 == 0 { 0 } else { 255 };
        let Some(sharp) = drawn(16.0, LINEAR, 4, stripes) else { return };
        let blurred = drawn(1.0, LINEAR, 4, stripes).unwrap();
        assert!(contrast(&blurred) < 8 && contrast(&sharp) > 200, "{} and {}", contrast(&blurred), contrast(&sharp));
        let rows = |_: u32, y: u32| (y.wrapping_mul(0x9E37_79B1) >> 24) as u8;
        let (plain, even) = (drawn(1.0, LINEAR, 1, rows).unwrap(), drawn(16.0, LINEAR, 1, rows).unwrap());
        assert!(contrast(&even) <= contrast(&plain), "{} without, {} with", contrast(&plain), contrast(&even));
        assert_eq!(drawn(1.0, 0, 4, stripes), drawn(16.0, 0, 4, stripes));
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn an_upscaled_texture_takes_its_place_when_ready() {
        const LINEAR: u32 = 0x2 | 0x4 | 1 << 24;
        let slanted = |x: u32, y: u32| if x * 2 > y + 17 { 230 } else { 20 };
        let (near, far) = ([0.25; 2], [3.0; 2]);
        let start = |upscale: TextureUpscale, budget: Option<u64>| {
            let mut hardware = hardware::Hardware::new().ok()?;
            hardware.upscaled_budget = budget.unwrap_or(hardware.upscaled_budget);
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            resources.textures.set_upscale(upscale);
            Some(resources)
        };
        for levels in [1, 4] {
            let Some(mut off) = start(TextureUpscale::Off, None) else { return };
            let plain = [near, far].map(|times| drawn_times(&mut off, times, LINEAR, levels, slanted));
            for upscale in [TextureUpscale::Smooth, TextureUpscale::Crisp, TextureUpscale::Crisp4x] {
                let mut resources = start(upscale, None).unwrap();
                assert!(drawn_times(&mut resources, near, LINEAR, levels, slanted) == plain[0], "the texture itself draws at once");
                let began = std::time::Instant::now();
                let upscaled = loop {
                    let drawn = drawn_times(&mut resources, near, LINEAR, levels, slanted);
                    if drawn != plain[0] {
                        break drawn;
                    }
                    assert!(began.elapsed().as_secs() < 10, "{upscale:?} never came");
                };
                let between = |pixels: &[u8]| pixels.iter().filter(|red| (30..220).contains(*red)).count();
                let narrower = |pixels: &[u8]| upscale == TextureUpscale::Smooth || between(pixels) < between(&plain[0]) * 3 / 4;
                assert!(narrower(&upscaled), "{} against {}", between(&upscaled), between(&plain[0]));
                let distant = drawn_times(&mut resources, far, LINEAR, levels, slanted);
                if levels > 1 {
                    assert!(distant.iter().zip(&plain[1]).all(|(a, b)| a.abs_diff(*b) <= 2), "{upscale:?} from a distance");
                }
                assert!(drawn_times(&mut resources, near, 0, levels, slanted) == drawn_times(&mut off, near, 0, levels, slanted));
                let hardware = resources.hardware.as_mut().unwrap();
                hardware.anisotropy = hardware.device_anisotropy();
                assert!(narrower(&drawn_times(&mut resources, near, LINEAR, levels, slanted)));

                let mut without_room = start(upscale, Some(1 << 10)).unwrap();
                for _ in 0..30 {
                    assert!(drawn_times(&mut without_room, near, LINEAR, levels, slanted) == plain[0]);
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn letters_added_to_redrawn_text_leave_the_others_as_they_are() {
        let start = || {
            let mut resources = Resources { hardware: Some(hardware::Hardware::new().ok()?), ..Default::default() };
            resources.textures.set_redraw(true);
            Some(resources)
        };
        let letters = |count: u32| {
            move |x: u32, y: u32| {
                let y = 63 - y;
                let (letter, from) = (x / 8, x as f32 % 8.0 - (y as f32 - 4.0) / 6.0);
                if letter < count && (4..14 + letter).contains(&y) { ((1.5 - (from - 1.5).abs()).clamp(0.0, 1.0) * 255.0) as u8 } else { 0 }
            }
        };
        let shown = |resources: &mut Resources, count: u32| drawn_channel(resources, [0.5; 2], 0, 1, 2, letters(count));
        let redrawn = |count: u32| {
            let mut resources = start()?;
            let plain = shown(&mut resources, count);
            let began = std::time::Instant::now();
            loop {
                let drawn = shown(&mut resources, count);
                if drawn != plain {
                    return Some((resources, plain, drawn));
                }
                assert!(began.elapsed().as_secs() < 10, "never redrawn");
            }
        };
        let Some((mut resources, _, three)) = redrawn(3) else { return };
        let (_, plain, four) = redrawn(4).unwrap();
        assert!(three != four && plain != four);
        let began = std::time::Instant::now();
        loop {
            resources.textures.begin_list();
            let drawn = shown(&mut resources, 4);
            if drawn == four {
                break;
            }
            assert!(drawn == three, "the letters before, until all are redrawn");
            assert!(began.elapsed().as_secs() < 10, "the fourth never came");
        }
        resources.textures.begin_list();
        assert!(shown(&mut resources, 3) == three);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn upscaled_textures_keep_to_their_room() {
        let Ok(mut hardware) = hardware::Hardware::new() else { return };
        const BUDGET: u64 = 170_000;
        hardware.upscaled_budget = BUDGET;
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        resources.textures.set_upscale(TextureUpscale::Crisp);
        for step in 0..5u32 {
            resources.textures.forget();
            let slanted = |x: u32, y: u32| if x * 2 > y + 17 + step * 4 { 230 } else { 20 };
            let plain = drawn_times(&mut resources, [0.25; 2], 0x2, 1, slanted);
            let began = std::time::Instant::now();
            while drawn_times(&mut resources, [0.25; 2], 0x2, 1, slanted) == plain {
                assert!(began.elapsed().as_secs() < 10, "texture {step} never came");
            }
            assert!(resources.hardware.as_ref().unwrap().upscaled_bytes <= BUDGET);
        }
    }

    #[test]
    fn a_full_cache_drops_idle_textures_first() {
        let key = |n: u32| (0x1000 * (n + 1), TextureFormat::Rgba8, 8, 8, 1);
        let mut cache = TextureCache { threaded_lookup: Some(false), ..Default::default() };
        for n in 0..4 {
            cache.begin_list();
            cache.decoded(key(n), &[n as u8; 256]);
        }
        cache.begin_list();
        let kept = cache.decoded(key(0), &[0; 256]).0;
        cache.make_room(3 * 64);
        assert!(!cache.entries.contains_key(&key(1)) && cache.entries.len() == 3);
        cache.make_room(64);
        assert_eq!((cache.entries.len(), cache.texels), (1, 64));
        assert!(Arc::ptr_eq(&kept, &cache.decoded(key(0), &[0; 256]).0), "not decoded again");
    }

    #[test]
    fn changing_textures_and_those_in_the_pack_are_not_upscaled() {
        let key = (0x1000, TextureFormat::Rgba8, 16, 16, 1);
        let wraps = [Wrap::Repeat; 2];
        let bytes = |seed: u32| (0..1024).map(|i| (i * seed >> 3) as u8).collect::<Vec<u8>>();
        let mut cache = TextureCache { threaded_lookup: Some(false), ..Default::default() };
        cache.set_upscale(TextureUpscale::Crisp);
        cache.begin_list();
        cache.decoded(key, &bytes(3));
        let first = cache.upscaled(key, wraps, true, true).expect("a texture never changed");
        assert!(Arc::ptr_eq(&first, &cache.upscaled(key, wraps, true, true).unwrap()), "made once");
        let clamped = cache.upscaled(key, [Wrap::ClampToEdge; 2], true, true).unwrap();
        assert_ne!(first.hash(), clamped.hash());
        assert_ne!(first.hash(), cache.upscaled(key, wraps, false, true).unwrap().hash());
        assert_eq!(clamped.hash(), cache.upscaled(key, [Wrap::ClampToBorder; 2], true, true).unwrap().hash());
        for (change, wait) in [(1, 60), (2, 120), (3, 240)] {
            cache.decoded(key, &bytes(3 + change));
            for list in 0..wait {
                assert!(cache.upscaled(key, wraps, true, true).is_none(), "change {change}, list {list}");
                cache.begin_list();
            }
            assert!(cache.upscaled(key, wraps, true, true).is_some(), "change {change}");
        }
        cache.set_pack(Some(crate::pack::pack_for(&bytes(3), TextureFormat::Rgba8, 16, 16)));
        assert!(cache.decoded(key, &bytes(3)).1.is_some() && cache.upscaled(key, wraps, true, true).is_none(), "the pack has it");
        cache.set_upscale(TextureUpscale::Off);
        assert!(cache.decoded(key, &bytes(9)).1.is_none());
        cache.set_pack(None);
        cache.set_redraw(true);
        cache.begin_list();
        let opaque = (0x3000, TextureFormat::Rgb565, 16, 16, 1);
        cache.decoded(opaque, &bytes(3)[..512]);
        assert!(cache.upscaled(opaque, wraps, true, true).is_none(), "not a format of text");
        let mipped = (0x4000, TextureFormat::Rgba8, 16, 16, 2);
        cache.decoded(mipped, &[bytes(3), bytes(3)[..256].to_vec()].concat());
        assert!(cache.upscaled(mipped, wraps, true, true).is_none());
        cache.decoded(key, &bytes(3));
        assert!(cache.upscaled(key, [Wrap::MirroredRepeat; 2], true, true).is_none());
        let sheet = (0x2000, TextureFormat::A8, 16, 16, 1);
        let mut seed = 3;
        let mut change = |cache: &mut TextureCache| {
            seed += 1;
            cache.decoded(sheet, &bytes(seed)[..256]);
        };
        change(&mut cache);
        assert!(cache.upscaled(sheet, wraps, true, true).is_some());
        for _ in 0..4 {
            change(&mut cache);
            for _ in 0..20 {
                assert!(cache.upscaled(sheet, wraps, true, true).is_none());
                cache.begin_list();
            }
            assert!(cache.upscaled(sheet, wraps, true, true).is_some());
            (0..WRITING).for_each(|_| cache.begin_list());
        }
        for lists in [3, 3, 40, 3, 3, 40, 3, 60, 3] {
            change(&mut cache);
            (0..lists).for_each(|_| cache.begin_list());
        }
        change(&mut cache);
        for _ in 0..120 {
            assert!(cache.upscaled(sheet, wraps, true, true).is_none());
            cache.begin_list();
        }
        assert!(cache.upscaled(sheet, wraps, true, true).is_some());
        cache.set_upscale(TextureUpscale::Crisp);
        cache.decoded(sheet, &bytes(3)[..256]);
        cache.decoded(opaque, &bytes(3)[..512]);
        assert!(cache.upscaled(sheet, wraps, true, false).is_some() && cache.upscaled(opaque, wraps, true, false).is_none());
        assert!(cache.upscaled(opaque, wraps, true, true).is_some());
        cache.set_redraw(false);
        cache.decoded(sheet, &bytes(3)[..256]);
        assert!(cache.upscaled(sheet, wraps, true, false).is_none());
    }

    #[test]
    fn units_read_for_normals_and_shadows_are_told_from_pictures() {
        let mut registers = target_registers();
        assert!((0..3).all(|unit| !reads_normals(&registers, unit) && !crate::lighting::shadow_unit(&registers, unit)));
        (registers[0x0C8], registers[0x0CA]) = (0x4, 0x6);
        assert_eq!([0, 1, 2].map(|unit| reads_normals(&registers, unit)), [false, true, false]);
        registers[0x0CA] = 1;
        registers[crate::lighting::REG_ENABLE] = 1;
        registers[0x1C3] = 1 << 28 | 2 << 22 | 1;
        assert_eq!([0, 1, 2].map(|unit| reads_normals(&registers, unit)), [false, false, true]);
        assert_eq!([0, 1, 2].map(|unit| crate::lighting::shadow_unit(&registers, unit)), [true, false, false]);
    }

    #[test]
    fn textures_are_checked_once_a_list_unless_drawn_over() {
        let mut cache = TextureCache::default();
        let key = (0x1000, TextureFormat::Rgba8, 8, 8, 1);
        cache.begin_list();
        assert!(cache.checked(key, 256).is_none(), "never seen");
        cache.decoded(key, &[0x11; 256]);
        assert!(cache.checked(key, 256).is_some());
        cache.wrote(0x5000, 0x100);
        assert!(cache.checked(key, 256).is_some(), "a draw somewhere else");
        cache.wrote(0x1080, 0x10);
        assert!(cache.checked(key, 256).is_none(), "a draw over it");
        cache.decoded(key, &[0x11; 256]);
        assert!(cache.checked(key, 256).is_some(), "checked again after the draw");
        cache.wrote(0x5000, 0x100);
        assert!(cache.checked(key, 256).is_some(), "drawn over before it was checked");
        cache.wrote(0x1080, 0x10);
        assert!(cache.checked(key, 256).is_none(), "drawn over again");
        cache.begin_list();
        assert!(cache.checked(key, 256).is_none(), "a new list");
    }

    #[test]
    fn a_partly_changed_texture_decodes_as_a_whole_one_would() {
        for format in [TextureFormat::Etc1, TextureFormat::Etc1A4, TextureFormat::Rgba8] {
            let (width, height) = (32, 16);
            let size = (width * height * format.bits_per_pixel() / 8) as usize;
            let before: Vec<u8> = (0..size + size / 4).map(|i| (i * 7 % 251) as u8).collect();
            let mut after = before.clone();
            let tile = size / 8;
            let change = |bytes: &mut [u8]| bytes.iter_mut().for_each(|byte| *byte = byte.wrapping_mul(3).wrapping_add(1));
            change(&mut after[6 * tile..7 * tile]);
            change(&mut after[size + tile..size + 2 * tile]);
            let key = (0x1000, format, width, height, 2);
            let mut cache = TextureCache::default();
            let old = cache.decoded(key, &before).0;
            let updated = cache.decoded(key, &after).0;
            let whole = TextureCache::default().decoded(key, &after).0;
            assert_eq!(updated, whole, "{format:?}");
            let sampled = TextureCache { fast: Some(false), ..TextureCache::default() }.decoded(key, &after).0;
            assert_eq!(sampled, whole, "{format:?} fast");
            let changed = old.iter().zip(updated.iter()).enumerate().filter(|(_, (a, b))| a != b);
            let mut levels = [false; 2];
            for (index, _) in changed {
                let (level, index, width) = match index as u32 {
                    index if index < width * height => (0, index, width),
                    index => (1, index - width * height, width / 2),
                };
                let (x, y) = (index % width, index / width);
                assert_eq!((x / 8, y / 8), [(2, 1), (1, 0)][level], "{format:?} changed outside the tile, at {x}, {y} of size {level}");
                levels[level] = true;
            }
            assert_eq!(levels, [true; 2], "{format:?} changed nothing in a size");
        }
    }

    #[test]
    fn the_texture_cache_notices_changed_bytes() {
        let mut cache = TextureCache::default();
        let key = (0x1000, TextureFormat::Rgba8, 8, 8, 1);
        let first = cache.decoded(key, &[0x11; 256]).0;
        let again = cache.decoded(key, &[0x11; 256]).0;
        assert!(Arc::ptr_eq(&first, &again));
        let changed = cache.decoded(key, &[0x22; 256]).0;
        assert_ne!(first[0], changed[0]);
    }

    #[test]
    fn edges_through_pixel_centers_follow_the_pica() {
        let registers = target_registers();
        let corner = |x: f32, y: f32| Vertex {
            clip: [x / 4.0 - 1.0, y / 4.0 - 1.0, -0.5, 1.0],
            color: RED,
            texcoords: [[0.0; 2]; 3],
            quaternion: [0.0, 0.0, 0.0, 1.0],
            view: [0.0; 3],
            texcoord0_w: 1.0,
        };
        for (left, right) in [(1.5, 3.5), (1.4999967, 3.499992)] {
            let quad = [(left, 1.5), (right, 1.5), (right, 3.5), (left, 1.5), (right, 3.5), (left, 3.5)];
            let mut memory = ConsoleMemory::default();
            rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &quad.map(|(x, y)| corner(x, y)));
            let covered: Vec<(u32, u32)> = (0..8)
                .flat_map(|y| (0..8).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    let mut raw = [0u8; 4];
                    memory.read(COLOR + crate::format::morton_offset(x, 7 - y, 8, 4), &mut raw);
                    raw != [0; 4]
                })
                .collect();
            assert_eq!(covered, [(1, 1), (2, 1), (1, 2), (2, 2)]);
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_covers_the_same_pixels() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;

        let mut seed = 1u32;
        let mut random = move |range: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % range
        };
        let mut coordinate = || {
            let sixteenths = random(SIZE * 16 + 1);
            let sixteenths = if random(2) == 0 { sixteenths / 8 * 8 + 8 } else { sixteenths };
            (sixteenths as f32 / 16.0) / (SIZE as f32 / 2.0) - 1.0
        };
        let mut software = ConsoleMemory::default();
        let mut gpu = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        let mut differing = 0;
        for _ in 0..200 {
            let triangle: Vec<Vertex> = (0..3)
                .map(|_| Vertex {
                    clip: [coordinate(), coordinate(), -0.5, 1.0],
                    color: RED,
                    texcoords: [[0.0; 2]; 3],
                    quaternion: [0.0, 0.0, 0.0, 1.0],
                    view: [0.0; 3],
                    texcoord0_w: 1.0,
                })
                .collect();
            let cleared = vec![0u8; (SIZE * SIZE * 4) as usize];
            software.write(COLOR, &cleared);
            gpu.write(COLOR, &cleared);
            rasterize_shaded(&registers, &mut software, &mut Resources::default(), &triangle);
            rasterize_shaded(&registers, &mut gpu, &mut resources, &triangle);
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            differing += (0..SIZE * SIZE)
                .filter(|i| {
                    let (mut a, mut b) = ([0u8; 4], [0u8; 4]);
                    software.read(COLOR + i * 4, &mut a);
                    gpu.read(COLOR + i * 4, &mut b);
                    a != b
                })
                .count();
        }
        assert_eq!(differing, 0);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_blends_and_masks_like_the_cpu() {
        const REG_BLEND_COLOR: usize = 0x103;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let logic_ops = hardware.logic_ops();
        let mut seed = 7u32;
        let mut random = move |range: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % range
        };
        let row = |k: u32, color: Vec4| -> Vec<Vertex> {
            let (bottom, top) = (k as f32 / 4.0 - 1.0, (k + 1) as f32 / 4.0 - 1.0);
            let corner = |x: f32, y: f32| Vertex {
                clip: [x, y, -0.5, 1.0],
                color,
                texcoords: [[0.0; 2]; 3],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            };
            vec![corner(-1.0, bottom), corner(1.0, bottom), corner(1.0, top), corner(-1.0, bottom), corner(1.0, top), corner(-1.0, top)]
        };
        let mut software = ConsoleMemory::default();
        let mut gpu = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        for round in 0..40 {
            let start: Vec<u8> = (0..64 * 4).map(|_| random(256) as u8).collect();
            software.write(COLOR, &start);
            gpu.write(COLOR, &start);
            let mut steps = [0u8; 8];
            for (k, steps) in steps.iter_mut().enumerate() {
                let mut registers = target_registers();
                if !logic_ops || random(2) == 0 {
                    let (color, alpha) = (random(6), random(6));
                    let factors = [random(16), random(16), random(16), random(16)];
                    registers[REG_COLOR_OPERATION] = 0x100;
                    registers[REG_BLEND_FUNC] =
                        color | alpha << 8 | factors[0] << 16 | factors[1] << 20 | factors[2] << 24 | factors[3] << 28;
                    registers[REG_BLEND_COLOR] = random(1 << 16) << 16 | random(1 << 16);
                    *steps = 1;
                } else {
                    registers[REG_COLOR_OPERATION] = 0;
                    registers[REG_LOGIC_OP] = random(16);
                }
                registers[REG_DEPTH_COLOR_MASK] = random(16) << 8;
                let color = std::array::from_fn(|_| (random(255) as f32 + 0.25) / 255.0);
                rasterize_shaded(&registers, &mut software, &mut Resources::default(), &row(k as u32, color));
                rasterize_shaded(&registers, &mut gpu, &mut resources, &row(k as u32, color));
            }
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            for (y, &steps) in steps.iter().enumerate() {
                for x in 0..8 {
                    let at = COLOR + crate::format::morton_offset(x, 7 - y as u32, 8, 4);
                    let (mut a, mut b) = ([0u8; 4], [0u8; 4]);
                    software.read(at, &mut a);
                    gpu.read(at, &mut b);
                    let off = a.iter().zip(&b).map(|(p, q)| p.abs_diff(*q)).max().unwrap_or(0);
                    assert!(off <= steps, "round {round}, row {y} is off by {off}, {a:?} against {b:?}");
                }
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn draws_in_a_row_read_their_own_uniforms() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let mov = |destination: u32, source: u32| 0x13 << 26 | destination << 21 | source << 12;
        unit.program[..3].copy_from_slice(&[mov(0, 0x00), mov(1, 0x20), 0x22 << 26]);
        unit.prepare();
        let mut registers = target_registers();
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        for base in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            registers[base] = 0x000F_000F;
        }
        let colors = [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]];
        let picks = [1, 0, 1, 0, 2, 2, 1, 1];
        let corners = |k: usize| {
            let (bottom, top) = (k as f32 / 4.0 - 1.0, (k + 1) as f32 / 4.0 - 1.0);
            [(-1.0, bottom), (1.0, bottom), (1.0, top), (-1.0, bottom), (1.0, top), (-1.0, top)]
        };
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        for shaded in [false, false, true, true] {
            let mut software = ConsoleMemory::default();
            let mut gpu = ConsoleMemory::default();
            for memory in [&mut software, &mut gpu] {
                memory.write(COLOR, &[0; 64 * 4]);
            }
            for (k, &pick) in picks.iter().enumerate() {
                let color = colors[pick];
                if shaded {
                    registers[0x0C0] = 0;
                    unit.float_uniforms[0] = color;
                    let inputs: Vec<_> = corners(k)
                        .iter()
                        .map(|&(x, y)| {
                            let mut input = [shader::ZERO; shader::INPUT_REGISTERS];
                            input[0] = [x, y, -0.5, 1.0];
                            input
                        })
                        .collect();
                    let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: None };
                    rasterize(&registers, &mut software, &mut Resources::default(), vertices);
                    rasterize(&registers, &mut gpu, &mut resources, vertices);
                } else {
                    registers[0x0C0] = 0x000E_000E;
                    registers[0x0C3] = u32::from_le_bytes(color.map(|c| (c * 255.0) as u8));
                    let vertices: Vec<Vertex> = corners(k)
                        .iter()
                        .map(|&(x, y)| Vertex {
                            clip: [x, y, -0.5, 1.0],
                            color: [1.0; 4],
                            texcoords: [[0.0; 2]; 3],
                            quaternion: [0.0, 0.0, 0.0, 1.0],
                            view: [0.0; 3],
                            texcoord0_w: 1.0,
                        })
                        .collect();
                    rasterize_shaded(&registers, &mut software, &mut Resources::default(), &vertices);
                    rasterize_shaded(&registers, &mut gpu, &mut resources, &vertices);
                }
            }
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            let (mut a, mut b) = ([0u8; 64 * 4], [0u8; 64 * 4]);
            software.read(COLOR, &mut a);
            gpu.read(COLOR, &mut b);
            assert!(a.chunks(4).all(|pixel| pixel != [0; 4]), "every pixel drawn, shaded {shaded}");
            assert!(a == b, "shaded {shaded}, {a:?} against {b:?}");
        }
    }

    #[test]
    fn only_the_top_screens_scenery_is_narrowed() {
        let top = (0.0, 0.0, 240.0, 400.0);
        let mut registers = target_registers();
        registers[REG_DEPTH_COLOR_MASK] = 1 | 4 << 4;
        let wide = [top, (0.0, 0.0, 480.0, 400.0), (0.0, 0.0, 400.0, 240.0), (0.0, 0.0, 240.0, 320.0)].map(|viewport| narrows_by(0.8, 1.0, &registers, viewport));
        assert_eq!(wide, [Some((1.0, 0.8)), Some((1.0, 0.8)), Some((0.8, 1.0)), None]);
        assert_eq!(narrows_by(1.0, 1.0, &registers, top), None, "the console's shape");
        let zoomed = |zoom| [top, (0.0, 0.0, 400.0, 240.0), (0.0, 0.0, 240.0, 320.0)].map(|viewport| narrows_by(0.75, zoom, &registers, viewport));
        assert_eq!(zoomed(0.5), [Some((0.5, 0.375)), Some((0.375, 0.5)), None], "zoomed out, both ways");
        assert_eq!(zoomed(1.25), [Some((1.25, 0.9375)), Some((0.9375, 1.25)), None], "zoomed in");
        assert_eq!(narrows_by(1.0, 1.25, &registers, (0.0, 0.0, 240.0, 320.0)), None, "the bottom screen");
        registers[REG_DEPTH_COLOR_MASK] = 1 | 1 << 4;
        assert_eq!(narrows_by(0.8, 0.8, &registers, top), None, "a fade over it");
    }

    #[test]
    fn the_field_of_view_scales_the_scenery_both_ways() {
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mov = |destination: u32, source: u32| 0x13 << 26 | destination << 21 | source << 12;
        unit.program[..3].copy_from_slice(&[mov(0, 0), mov(1, 1), 0x22 << 26]);
        unit.prepare();
        let quad = |w: f32, (x, y): (f32, f32)| -> Vec<[Vec4; shader::INPUT_REGISTERS]> {
            [(-0.5, -0.5), (0.75, -0.5), (0.75, 0.625), (-0.5, -0.5), (0.75, 0.625), (-0.5, 0.625)]
                .map(|(px, py)| {
                    let mut input = [shader::ZERO; shader::INPUT_REGISTERS];
                    input[0] = [px * x * w, py * y * w, -0.5 * w, w];
                    input[1] = [1.0, px, py, 1.0];
                    input
                })
                .to_vec()
        };
        let draw = |gpu: bool, own_view: bool, rows: u32, inputs: &[[Vec4; shader::INPUT_REGISTERS]]| {
            #[allow(unused_mut)]
            let mut resources = Resources { view: own_view.then_some((1.0, 1.0)), ..Resources::default() };
            #[cfg(feature = "vulkan")]
            if gpu {
                resources.hardware = hardware::Hardware::new().ok();
            }
            #[cfg(not(feature = "vulkan"))]
            let _ = gpu;
            let mut registers = target_registers();
            registers[REG_VIEWPORT_WIDTH] = float24(120.0);
            registers[REG_VIEWPORT_HEIGHT] = float24(rows as f32 / 2.0);
            registers[REG_COLOR_BUFFER_ADDRESS] = 0x10_0000 >> 3;
            registers[REG_DEPTH_BUFFER_ADDRESS] = 0x20_0000 >> 3;
            registers[REG_FRAMEBUFFER_DIMENSIONS] = 240 | ((rows - 1) << 12) | 1 << 24;
            registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 7 << 4 | 1 << 12;
            registers[REG_SHADER_OUTPUT_TOTAL] = 2;
            registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
            registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
            registers[REG_VS_OUTPUT_MASK] = 0b11;
            let mut memory = ConsoleMemory::default();
            let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &ShaderUnit::new(), inputs, order: None };
            rasterize(&registers, &mut memory, &mut resources, vertices);
            #[cfg(feature = "vulkan")]
            if let Some(hardware) = resources.hardware.as_mut() {
                hardware.flush(&mut memory).unwrap();
            }
            let mut bytes = vec![0u8; 240 * rows as usize * 4];
            memory.read(0x10_0000, &mut bytes);
            assert!(bytes.iter().any(|&byte| byte != 0), "something drawn");
            bytes
        };
        for gpu in [false, true] {
            let own = draw(gpu, false, 400, &quad(2.0, (1.0, 1.0)));
            for (percent, top_width, factors) in [(100, 400.0, (1.0, 1.0)), (125, 400.0, (0.8, 0.8)), (80, 400.0, (1.25, 1.25)), (125, 500.0, (0.8, 0.8 * 0.8))] {
                let expected = draw(gpu, false, 400, &quad(2.0, factors));
                assert_eq!(expected == own, percent == 100);
                let (flat, bottom) = (draw(gpu, false, 400, &quad(1.0, (1.0, 1.0))), draw(gpu, false, 320, &quad(2.0, (1.0, 1.0))));
                set_field_of_view(percent);
                set_wide(top_width);
                let seen = [draw(gpu, false, 400, &quad(2.0, (1.0, 1.0))), draw(gpu, false, 400, &quad(1.0, (1.0, 1.0))), draw(gpu, false, 320, &quad(2.0, (1.0, 1.0)))];
                let kept = draw(gpu, true, 400, &quad(2.0, (1.0, 1.0)));
                set_field_of_view(100);
                set_wide(400.0);
                assert!(seen == [expected, flat, bottom], "{percent} percent at {top_width}, on the GPU {gpu}");
                assert!(kept == own, "the game's own view, {percent} percent at {top_width}, on the GPU {gpu}");
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn lighter_passes_draw_the_same() {
        const OTHER: u32 = COLOR + 0x1000;
        let mut drawn = Vec::new();
        for tile_passes in [false, true] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            hardware.tile_passes = tile_passes;
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            let mut gpu = ConsoleMemory::default();
            for addr in [COLOR, OTHER] {
                gpu.write(addr, &[0; 64 * 4]);
            }
            for k in 0..24usize {
                if k == 10 || k == 11 || k == 17 {
                    let (addr, fill) = (if k == 11 { OTHER } else { COLOR }, [k as u8 * 9, 3, 200, 255].repeat(64));
                    gpu.write(addr, &fill);
                    resources.hardware.as_mut().unwrap().filled(addr, &fill).unwrap();
                }
                let mut registers = target_registers();
                if k % 2 == 1 {
                    registers[REG_COLOR_BUFFER_ADDRESS] = OTHER >> 3;
                    registers[REG_DEPTH_BUFFER_ADDRESS] = (DEPTH + 0x1000) >> 3;
                }
                let (x, y) = ((k % 5) as f32 * 0.3 - 1.0, (k % 7) as f32 * 0.2 - 1.0);
                let color = [(k * 10) as f32 / 255.0, 1.0 - (k * 7) as f32 / 255.0, (k % 3) as f32 / 2.0, 1.0];
                let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
                rasterize_shaded(&registers, &mut gpu, &mut resources, &[vertex(x, y), vertex(x + 1.0, y), vertex(x, y + 1.0)]);
            }
            let hardware = resources.hardware.as_mut().unwrap();
            let passes = hardware.renderings();
            hardware.flush(&mut gpu).unwrap();
            let (mut a, mut b) = ([0u8; 64 * 4], [0u8; 64 * 4]);
            gpu.read(COLOR, &mut a);
            gpu.read(OTHER, &mut b);
            assert!(a != b && a.chunks(4).any(|pixel| pixel != &a[..4]), "both buffers drawn");
            drawn.push((a, b, passes));
        }
        assert!(drawn[0].0 == drawn[1].0 && drawn[0].1 == drawn[1].1, "{:?} against {:?}", drawn[0], drawn[1]);
        assert!(drawn[1].2 < drawn[0].2 / 2, "{} passes against {}", drawn[1].2, drawn[0].2);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn uniforms_survive_a_ring_flush_between_draws() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let mov = |destination: u32, source: u32| 0x13 << 26 | destination << 21 | source << 12;
        unit.program[..3].copy_from_slice(&[mov(0, 0x00), mov(1, 0x20), 0x22 << 26]);
        let mut registers = target_registers();
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        for base in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            registers[base] = 0x000F_000F;
        }
        registers[0x0C0] = 0x00E0_00E0;
        registers[0x0C2] = 0x0001_0001;
        registers[0x0C3] = 0xFF80_40C0;
        let colors = [[1.0, 0.5, 0.25, 1.0], [0.5, 1.0, 0.75, 1.0], [0.25, 0.5, 1.0, 1.0]];
        let picks = [1, 1, 1, 0, 0, 0, 2, 2];
        let corners = |k: usize| {
            let (bottom, top) = (k as f32 / 4.0 - 1.0, (k + 1) as f32 / 4.0 - 1.0);
            [(-1.0, bottom), (1.0, bottom), (1.0, top), (-1.0, bottom), (1.0, top), (-1.0, top)]
        };
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        let mut software = ConsoleMemory::default();
        let mut gpu = ConsoleMemory::default();
        for memory in [&mut software, &mut gpu] {
            memory.write(COLOR, &[0; 64 * 4]);
        }
        let mut inputs = vec![[shader::ZERO; shader::INPUT_REGISTERS]; 65536];
        let order: Vec<u32> = (0..6).collect();
        for (k, &pick) in picks.iter().enumerate() {
            unit.float_uniforms[0] = colors[pick];
            for (input, &(x, y)) in inputs.iter_mut().zip(&corners(k)) {
                input[0] = [x, y, -0.5, 1.0];
            }
            let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: Some(&order) };
            rasterize(&registers, &mut software, &mut Resources::default(), vertices);
            assert!(rasterize(&registers, &mut gpu, &mut resources, vertices).is_some());
        }
        resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
        let (mut a, mut b) = ([0u8; 64 * 4], [0u8; 64 * 4]);
        software.read(COLOR, &mut a);
        gpu.read(COLOR, &mut b);
        assert!(a.chunks(4).all(|pixel| pixel != [0; 4]), "every pixel drawn");
        assert!(a == b, "{a:?} against {b:?}");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_later_write_back_gives_what_a_flush_would_have() {
        for scale in [1, 2] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            hardware.set_scale(scale);
            let mut first = target_registers();
            first[REG_DEPTH_COLOR_MASK] |= 1 << 12;
            let mut second = first.clone();
            second[REG_COLOR_BUFFER_ADDRESS] = 0x5000 >> 3;
            second[REG_DEPTH_BUFFER_ADDRESS] = 0x7000 >> 3;
            let mut memory = ConsoleMemory::default();
            for (i, byte) in memory.flat[..0x8000].iter_mut().enumerate() {
                *byte = i as u8;
            }
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            let half = |z, color| cover(z, color)[..3].to_vec();
            rasterize_shaded(&first, &mut memory, &mut resources, &half(-0.5, RED));
            rasterize_shaded(&second, &mut memory, &mut resources, &half(-0.25, GREEN));

            let mut taken = Vec::new();
            for round in 0..2u8 {
                memory.write(COLOR + 4 * u32::from(round), &[9, 8, 7, round]);
                let before = memory.flat.clone();
                let hardware = resources.hardware.as_mut().unwrap();
                let later = hardware.copy_drawn(&mut memory).unwrap().expect("something was drawn");
                assert!(memory.flat == before, "memory is left alone");
                taken.push((later, before));
                memory.write(COLOR + 64, &[round; 8]);
                rasterize_shaded(&first, &mut memory, &mut resources, &half(-0.75, if round == 0 { GREEN } else { RED }));
            }
            let pieces: Vec<_> = taken
                .into_iter()
                .map(|(later, before)| (std::thread::spawn(later).join().unwrap().unwrap(), before))
                .collect();

            for (rounds, (pieces, mut held)) in pieces.into_iter().enumerate() {
                let Ok(mut hardware) = hardware::Hardware::new() else { return };
                hardware.set_scale(scale);
                let mut memory = ConsoleMemory::default();
                for (i, byte) in memory.flat[..0x8000].iter_mut().enumerate() {
                    *byte = i as u8;
                }
                let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
                rasterize_shaded(&first, &mut memory, &mut resources, &half(-0.5, RED));
                rasterize_shaded(&second, &mut memory, &mut resources, &half(-0.25, GREEN));
                memory.write(COLOR, &[9, 8, 7, 0]);
                if rounds == 1 {
                    resources.hardware.as_mut().unwrap().copy_drawn(&mut memory).unwrap();
                    memory.write(COLOR + 64, &[0; 8]);
                    rasterize_shaded(&first, &mut memory, &mut resources, &half(-0.75, GREEN));
                    memory.write(COLOR + 4, &[9, 8, 7, 1]);
                }
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
                assert_eq!(pieces.len(), 4, "two colors and two depths");
                for (addr, bytes) in &pieces {
                    held[*addr as usize..*addr as usize + bytes.len()].copy_from_slice(bytes);
                }
                assert!(held == memory.flat, "scale {scale}, copy {rounds}");
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_guards_what_it_draws() {
        struct Guarded<'a>(&'a mut ConsoleMemory, Vec<(u32, u32)>, Vec<(u32, u32)>);
        impl GpuMemory for Guarded<'_> {
            fn read(&mut self, addr: u32, out: &mut [u8]) {
                self.0.read(addr, out)
            }
            fn write(&mut self, addr: u32, data: &[u8]) {
                self.0.write(addr, data)
            }
            fn guard(&mut self, addr: u32, len: u32) {
                self.1.push((addr, len))
            }
            fn guard_writes(&mut self, addr: u32, len: u32) {
                self.2.push((addr, len))
            }
        }
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        registers[REG_DEPTH_COLOR_MASK] |= 1 << 12;
        let mut memory = ConsoleMemory::default();
        let mut guarded = Guarded(&mut memory, Vec::new(), Vec::new());
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, RED));
        assert_eq!(guarded.1, [(DEPTH, 8 * 8 * 4)]);
        assert_eq!(guarded.2, [(COLOR, 8 * 8 * 4), (DEPTH, 8 * 8 * 4)]);
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, RED));
        assert_eq!((guarded.1.len(), guarded.2.len()), (1, 2));
        resources.hardware.as_mut().unwrap().flush(&mut guarded).unwrap();
        guarded.0.write(DEPTH, &[0xFF; 8 * 8 * 4]);
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, GREEN));
        assert_eq!((guarded.1.len(), guarded.2.len()), (2, 4));

        let hardware = resources.hardware.as_mut().unwrap();
        hardware.sync_depth(&mut memory, COLOR, DEPTH + 8 * 8 * 4 - COLOR).unwrap();
        assert!(pixels(&mut memory).iter().all(|&p| p == [255, 0, 0, 255]));
        let mut depth = [0u8; 8 * 8 * 4];
        memory.read(DEPTH, &mut depth);
        assert!(depth.as_chunks::<4>().0.iter().all(|sample| sample[..3] != [0xFF; 3]), "the depth drawn came back");
    }

    #[test]
    fn fog_mixes_in_by_depth() {
        let mut registers = target_registers();
        registers[REG_DEPTHMAP_ENABLE] = 1;
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_VIEWPORT_DEPTH_NEAR] = float24(0.0);
        registers[crate::fog::REG_MODE] |= 5;
        registers[crate::fog::REG_COLOR] = 0x00_80_40_20;
        let mut resources = Resources::default();
        for entry in 0..crate::fog::ENTRIES as u32 {
            let factor = (2048 - entry * 16).min(2047);
            resources.fog_table.write(&mut registers, (factor << 13) | (0x2000 - 16));
        }
        let mut memory = ConsoleMemory::default();
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        assert!(pixels(&mut memory).iter().all(|&p| p == [143, 32, 64, 255]), "{:?}", pixels(&mut memory)[0]);

        #[cfg(feature = "vulkan")]
        if let Ok(hardware) = hardware::Hardware::new() {
            let mut gpu = ConsoleMemory::default();
            resources.hardware = Some(hardware);
            rasterize_shaded(&registers, &mut gpu, &mut resources, &cover(-0.5, RED));
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            assert!(pixels(&mut gpu).iter().all(|&p| p == [143, 32, 64, 255]), "{:?}", pixels(&mut gpu)[0]);
        }
    }

    fn sized(registers: &mut [u32], width: u32, height: u32) {
        registers[REG_VIEWPORT_WIDTH] = float24(width as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(height as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = width | ((height - 1) << 12) | 1 << 24;
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_screen_comes_from_the_newest_buffer_at_its_address() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        sized(&mut registers, 8, 16);
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        let mut transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 8,
            output_width: 8,
            output_height: 16,
            copy: (8, 16),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
        };
        for (color, height) in [(RED, 16), (GREEN, 8)] {
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, color));
            (transfer.output_height, transfer.copy) = (height, (8, height));
            assert!(resources.hardware.as_mut().unwrap().display_transfer(&mut memory, &transfer).unwrap());
        }
        let hardware = resources.hardware.as_mut().unwrap();
        for written_back in [false, true] {
            if written_back {
                hardware.flush(&mut memory).unwrap();
            }
            let mut guest = [0u8; 256];
            memory.read(OUTPUT, &mut guest);
            let shown = hardware.screen(OUTPUT, (8, 8), 8, ColorFormat::Rgba8, &guest).expect("the GPU holds it");
            assert_eq!(shown.size, (8, 8), "written back: {written_back}");
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_fill_over_all_that_was_drawn_guards_the_next_draw_again() {
        struct Guarded<'a>(&'a mut ConsoleMemory, Vec<(u32, u32)>);
        impl GpuMemory for Guarded<'_> {
            fn read(&mut self, addr: u32, out: &mut [u8]) {
                self.0.read(addr, out)
            }
            fn write(&mut self, addr: u32, data: &[u8]) {
                self.0.write(addr, data)
            }
            fn guard_writes(&mut self, addr: u32, len: u32) {
                self.1.push((addr, len))
            }
        }
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        sized(&mut registers, 8, 16);
        registers[REG_VIEWPORT_XY] = 8 << 16;
        registers[REG_VIEWPORT_HEIGHT] = float24(4.0);
        let mut memory = ConsoleMemory::default();
        let mut guarded = Guarded(&mut memory, Vec::new());
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, RED));
        assert_eq!(guarded.1, [(COLOR, 256)]);
        let fill = [0u8; 256];
        guarded.0.write(COLOR, &fill);
        resources.hardware.as_mut().unwrap().filled(COLOR, &fill).unwrap();
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, GREEN));
        assert_eq!(guarded.1, [(COLOR, 256), (COLOR, 256)]);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn rows_drawn_after_a_fill_come_from_the_buffer_that_drew_them() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut tall = target_registers();
        sized(&mut tall, 8, 16);
        tall[REG_DEPTH_COLOR_MASK] |= 1 << 12;
        let mut short = target_registers();
        short[REG_DEPTH_COLOR_MASK] |= 1 << 12;
        short[REG_DEPTH_BUFFER_ADDRESS] = 0x5000 >> 3;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&tall, &mut memory, &mut resources, &cover(-0.5, RED));
        let fill = [0u8; 256];
        memory.write(COLOR, &fill);
        resources.hardware.as_mut().unwrap().filled(COLOR, &fill).unwrap();
        rasterize_shaded(&short, &mut memory, &mut resources, &cover(-0.5, GREEN));
        let hardware = resources.hardware.as_mut().unwrap();
        let texture = |height| DrawnTexture { addr: COLOR, width: 8, height, format: ColorFormat::Rgba8 };
        assert!(hardware.holds(&texture(8)));
        assert!(!hardware.holds(&texture(16)));
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 8,
            output_width: 8,
            output_height: 8,
            copy: (8, 8),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
        };
        assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
        hardware.flush(&mut memory).unwrap();
        let mut out = [0u8; 256];
        memory.read(OUTPUT, &mut out);
        assert!(out.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [0, 255, 0, 255]));
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn rows_another_buffer_drew_are_there_when_a_later_draw_reaches_them() {
        let draw = |hardware: Option<hardware::Hardware>| {
            let mut short = target_registers();
            short[REG_DEPTH_COLOR_MASK] |= 1 << 12;
            short[REG_DEPTH_BUFFER_ADDRESS] = 0x5000 >> 3;
            let mut tall = target_registers();
            sized(&mut tall, 8, 16);
            tall[REG_DEPTH_COLOR_MASK] |= 1 << 12;
            tall[REG_DEPTH_BUFFER_ADDRESS] = 0x6000 >> 3;
            let mut memory = ConsoleMemory::default();
            let on_gpu = hardware.is_some();
            let mut resources = Resources { hardware, ..Default::default() };
            rasterize_shaded(&short, &mut memory, &mut resources, &cover(-0.5, GREEN));
            tall[REG_VIEWPORT_HEIGHT] = float24(4.0);
            rasterize_shaded(&tall, &mut memory, &mut resources, &cover(-0.5, RED));
            tall[REG_VIEWPORT_XY] = 8 << 16;
            tall[REG_VIEWPORT_WIDTH] = float24(2.0);
            rasterize_shaded(&tall, &mut memory, &mut resources, &cover(-0.5, RED));
            if on_gpu {
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            }
            let mut out = vec![0u8; 512];
            memory.read(COLOR, &mut out);
            out
        };
        let Ok(hardware) = hardware::Hardware::new() else { return };
        assert_eq!(draw(Some(hardware)), draw(None));
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_late_screen_is_the_picture_the_written_back_buffer_shows() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(device) = hardware::own_device() else { return };
        let mut hardware = hardware::Hardware::with_device(std::sync::Arc::new(device), true, None).unwrap();
        let mut registers = target_registers();
        sized(&mut registers, 8, 16);
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        registers[REG_VIEWPORT_WIDTH] = float24(2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(2.0);
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, GREEN));
        hardware = resources.hardware.take().unwrap();
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 8,
            output_width: 8,
            output_height: 16,
            copy: (8, 16),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
        };
        assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
        let mut guest = [0u8; 512];
        memory.read(OUTPUT, &mut guest);
        let shown = hardware.screen(OUTPUT, (8, 16), 8, ColorFormat::Rgba8, &guest).expect("the GPU holds it");
        assert!(hardware.picture(shown).unwrap().is_none(), "off: the CPU writes it back");
        set_late_screens(true);
        let picture = hardware.picture(shown);
        set_late_screens(false);
        let (pixels, scale2) = picture.unwrap().expect("a late picture");
        assert_eq!(scale2, 2, "native size");
        hardware.sync(&mut memory, OUTPUT, 512).unwrap();
        memory.read(OUTPUT, &mut guest);
        let expected: Vec<u8> = (0..8)
            .flat_map(|y| (0..16).map(move |x| (x * 8 + (7 - y)) * 4))
            .flat_map(|at| ColorFormat::Rgba8.decode(&guest[at..at + 4]))
            .collect();
        assert_ne!(&expected[..4], &expected[expected.len() - 4..], "not one color");
        assert_eq!(*pixels, expected);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn rows_written_after_a_fill_reach_textures_and_the_buffer() {
        const OUTPUT: u32 = 0x10_0000;
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let mut registers = target_registers();
            sized(&mut registers, 8, 16);
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            let fill = [0u8; 256];
            memory.write(COLOR, &fill);
            let hardware = resources.hardware.as_mut().unwrap();
            hardware.filled(COLOR, &fill).unwrap();
            hardware.sync(&mut memory, COLOR, 256).unwrap();
            let mut green = [0u8; 4];
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
            memory.write(COLOR, &green.repeat(64));
            let texture = DrawnTexture { addr: COLOR, width: 8, height: 8, format: ColorFormat::Rgba8 };
            assert!(!hardware.holds(&texture), "the texture comes from memory");
            hardware.sync(&mut memory, COLOR + 256, 256).unwrap();
            let transfer = hardware::Transfer {
                input: COLOR,
                output: OUTPUT,
                input_width: 8,
                output_width: 8,
                output_height: 16,
                copy: (8, 16),
                scale: (1, 1),
                flip: false,
                input_linear: false,
                output_tiled: false,
                input_format: ColorFormat::Rgba8,
                output_format: ColorFormat::Rgba8,
            };
            assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
            hardware.flush(&mut memory).unwrap();
            let mut out = [0u8; 512];
            memory.read(OUTPUT, &mut out);
            let pixels: Vec<[u8; 4]> = out.as_chunks::<4>().0.iter().map(|p| ColorFormat::Rgba8.decode(p)).collect();
            assert_eq!(pixels.iter().filter(|&&p| p == [0, 255, 0, 255]).count(), 64, "the rows written are green");
            assert_eq!(pixels.iter().filter(|&&p| p == [255, 0, 0, 255]).count(), 64, "the rows drawn stay red");
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_buffer_written_back_unchanged_is_still_copied_on_the_gpu() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        sized(&mut registers, 8, 16);
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        let texture = DrawnTexture { addr: COLOR, width: 8, height: 16, format: ColorFormat::Rgba8 };
        assert!(hardware.holds(&texture));
        hardware.sync(&mut memory, COLOR, 512).unwrap();
        assert!(!hardware.holds(&texture), "memory has it");
        assert!(hardware.holds_unchanged(&mut memory, &texture), "the image is still memory's");
        let mut green = [0u8; 4];
        ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
        memory.write(COLOR, &green);
        assert!(!hardware.holds_unchanged(&mut memory, &texture), "the CPU wrote over it");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_buffer_written_back_read_with_smaller_sizes_comes_from_memory() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const BUFFER: u32 = 0x10000;
        let mut drawing = target_registers();
        sized(&mut drawing, 16, 16);
        drawing[REG_COLOR_BUFFER_ADDRESS] = BUFFER >> 3;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&drawing, &mut memory, &mut resources, &cover(-0.5, RED));
        resources.hardware.as_mut().unwrap().sync(&mut memory, BUFFER, 16 * 16 * 4).unwrap();
        let mut green = [0u8; 4];
        ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
        memory.write(BUFFER + 16 * 16 * 4, &green.repeat(8 * 8));

        let mut sampling = target_registers();
        sampling[REG_TEXTURE_CONFIG] = 1;
        sampling[REG_TEXTURE0_DIMENSIONS] = 16 | (16 << 16);
        sampling[REG_TEXTURE0_ADDRESS] = BUFFER >> 3;
        sampling[REG_TEXTURE0_LOD] = 1 << 16;
        sampling[0x0C0] = 0x3 | (0x3 << 16);
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            sampling[stage] = 0xF | (0xF << 16);
        }
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();
        rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
        resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
        assert!(pixels(&mut memory).iter().all(|&p| p == [0, 255, 0, 255]), "{:?}", pixels(&mut memory)[0]);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_buffer_used_again_keeps_the_rows_it_drew() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut wide = target_registers();
        sized(&mut wide, 16, 16);
        let narrow = target_registers();
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&wide, &mut memory, &mut resources, &cover(-0.5, RED));
        let fill = [0u8; 512];
        memory.write(COLOR, &fill);
        resources.hardware.as_mut().unwrap().filled(COLOR, &fill).unwrap();
        rasterize_shaded(&narrow, &mut memory, &mut resources, &cover(-0.5, GREEN));
        let hardware = resources.hardware.as_mut().unwrap();
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 16,
            output_width: 16,
            output_height: 16,
            copy: (16, 16),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
        };
        assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
        hardware.sync(&mut memory, COLOR + 512, 512).unwrap();
        let mut rest = [0u8; 512];
        memory.read(COLOR + 512, &mut rest);
        assert!(rest.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]), "the rows it drew stay red");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_fill_leaves_only_the_rest_of_the_drawing() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let fill = [0x11u8, 0x22, 0x33, 0x44].repeat(64);
        memory.write(COLOR, &fill);
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.filled(COLOR, &fill).unwrap();
        let mut rest = [0u8; 256];
        hardware.sync(&mut memory, COLOR, 256).unwrap();
        memory.read(COLOR + 256, &mut rest);
        assert_eq!(rest, [0; 256], "nothing over the filled rows had to come down");
        hardware.sync(&mut memory, COLOR + 256, 256).unwrap();
        memory.read(COLOR + 256, &mut rest);
        assert!(rest.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]), "the rest of the drawing does");
        let mut first = [0u8; 256];
        memory.read(COLOR, &mut first);
        assert_eq!(first[..], fill[..], "and the fill stays");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_fill_over_part_of_a_drawing_leaves_the_rest_on_the_gpu() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&target_registers(), &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.before_fill(&mut memory, COLOR, 100, 3).unwrap();
        memory.write(COLOR, &[0; 100]);
        hardware.filled(COLOR, &[0; 100]).unwrap();
        let mut all = [0u8; 256];
        memory.read(COLOR, &mut all);
        assert_eq!(all, [0; 256], "the drawing came down for the fill");
        hardware.sync(&mut memory, COLOR, 256).unwrap();
        memory.read(COLOR, &mut all);
        assert_eq!(all[..100], [0; 100], "the fill stays");
        assert!(all[100..].as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]), "the rest of the drawing comes down");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_texture_reaching_past_a_drawing_samples_like_memory() {
        let (Ok(first), Ok(second)) = (hardware::Hardware::new(), hardware::Hardware::new()) else { return };
        const SIZE: u32 = 32;
        const TARGET: u32 = 0x10_0000;
        let mut drawing = target_registers();
        drawing[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        drawing[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 4.0);
        drawing[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE / 2 - 1) << 12) | 1 << 24;
        let mut sampling = target_registers();
        sampling[REG_COLOR_BUFFER_ADDRESS] = TARGET >> 3;
        sampling[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        sampling[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        sampling[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        sampling[REG_TEXTURE_CONFIG] = 1;
        sampling[REG_TEXTURE0_DIMENSIONS] = SIZE | (SIZE << 16);
        sampling[REG_TEXTURE0_ADDRESS] = COLOR >> 3;
        sampling[0x0C0] = 0x3 | (0x3 << 16);
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            sampling[stage] = 0xF | (0xF << 16);
        }

        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let triangles: Vec<Vec<Vertex>> = (0..30)
            .map(|_| {
                let color = [random(), random(), random(), 1.0];
                (0..3)
                    .map(|_| Vertex {
                        clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -random(), 1.0],
                        color,
                        texcoords: [[0.0; 2]; 3],
                        quaternion: [0.0, 0.0, 0.0, 1.0],
                        view: [0.0; 3],
                        texcoord0_w: 1.0,
                    })
                    .collect()
            })
            .collect();
        let past: Vec<u8> = (0..SIZE * SIZE / 2 * 4).map(|_| (random() * 256.0) as u8).collect();
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();

        let mut results = Vec::new();
        for (hardware, back_first) in [(first, false), (second, true)] {
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            memory.write(COLOR + SIZE * SIZE / 2 * 4, &past);
            for triangle in &triangles {
                rasterize_shaded(&drawing, &mut memory, &mut resources, triangle);
            }
            if back_first {
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            }
            rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
            if !back_first {
                let mut drawn = vec![0u8; (SIZE * SIZE / 2 * 4) as usize];
                memory.read(COLOR, &mut drawn);
                assert!(drawn.iter().all(|&b| b == 0), "the drawing came down for the texture");
            }
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut sampled = vec![0u8; (SIZE * SIZE * 4) as usize];
            memory.read(TARGET, &mut sampled);
            results.push(sampled);
        }
        assert!(results[0] == results[1], "the copy samples as memory does");
        let colors: std::collections::HashSet<&[u8]> = results[0].chunks(4).collect();
        assert!(colors.len() > 8, "only {} colors", colors.len());
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_transfer_over_rows_it_does_not_read_stays_on_the_gpu() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        let transfer = |input: u32, output: u32| hardware::Transfer {
            input,
            output,
            input_width: 8,
            output_width: 8,
            output_height: 8,
            copy: (8, 8),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
        };
        assert!(hardware.display_transfer(&mut memory, &transfer(COLOR + 256, COLOR)).unwrap(), "the CPU did it");
        hardware.flush(&mut memory).unwrap();
        let mut out = [0u8; 256];
        memory.read(COLOR, &mut out);
        assert!(out.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]));
        assert!(!hardware.display_transfer(&mut memory, &transfer(COLOR + 256, COLOR + 384)).unwrap());
    }

    #[cfg(feature = "vulkan")]
    fn transferred(memory: &mut ConsoleMemory, resources: &mut Resources, rows: u32) -> Vec<[u8; 4]> {
        const OUTPUT: u32 = 0x10_0000;
        let hardware = resources.hardware.as_mut().unwrap();
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 8,
            output_width: 8,
            output_height: rows,
            copy: (8, rows),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
        };
        assert!(hardware.display_transfer(memory, &transfer).unwrap());
        hardware.flush(memory).unwrap();
        let mut out = vec![0u8; 8 * rows as usize * 4];
        memory.read(OUTPUT, &mut out);
        out.as_chunks::<4>().0.iter().map(|p| ColorFormat::Rgba8.decode(p)).collect()
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_pixel_written_after_a_fill_reaches_the_buffer() {
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            rasterize_shaded(&target_registers(), &mut memory, &mut resources, &cover(-0.5, RED));
            let (mut blue, mut green) = ([0u8; 4], [0u8; 4]);
            ColorFormat::Rgba8.encode([0, 0, 255, 255], &mut blue);
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
            let fill = blue.repeat(64);
            memory.write(COLOR, &fill);
            resources.hardware.as_mut().unwrap().filled(COLOR, &fill).unwrap();
            memory.write(COLOR + 4 * 37, &green);
            let pixels = transferred(&mut memory, &mut resources, 8);
            assert_eq!(pixels.iter().filter(|&&p| p == [0, 255, 0, 255]).count(), 1, "the pixel written");
            assert_eq!(pixels.iter().filter(|&&p| p == [0, 0, 255, 255]).count(), 63, "and the fill");
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_drawing_over_a_pixel_past_the_first_group_reaches_memory() {
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            let mut registers = target_registers();
            sized(&mut registers, 64, 64);
            registers[REG_DEPTH_BUFFER_ADDRESS] = 0x8_0000 >> 3;
            let (mut gray, mut green) = ([0u8; 4], [0u8; 4]);
            ColorFormat::Rgba8.encode([128, 128, 128, 255], &mut gray);
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
            let size = 64 * 64 * 4;
            memory.write(COLOR, &gray.repeat(64 * 64));
            let at = size as u32 - 4 * 3;
            memory.write(COLOR + at, &green);
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut all = vec![0u8; size];
            memory.read(COLOR, &mut all);
            let red = all.as_chunks::<4>().0.iter().filter(|p| ColorFormat::Rgba8.decode(&p[..]) == [255, 0, 0, 255]).count();
            assert_eq!(red, 64 * 64, "the drawing reached all of memory, the pixel past the first group too");
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_pixel_changed_in_memory_of_one_pixel_reaches_the_buffer() {
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let mut registers = target_registers();
            sized(&mut registers, 8, 16);
            registers[REG_VIEWPORT_XY] = 8 << 16;
            registers[REG_VIEWPORT_HEIGHT] = float24(4.0);
            let (mut gray, mut green) = ([0u8; 4], [0u8; 4]);
            ColorFormat::Rgba8.encode([128, 128, 128, 255], &mut gray);
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
            memory.write(COLOR, &gray.repeat(128));
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            resources.hardware.as_mut().unwrap().sync(&mut memory, COLOR + 256, 256).unwrap();
            memory.write(COLOR + 256 + 4 * 5, &green);
            let pixels = transferred(&mut memory, &mut resources, 16);
            assert_eq!(pixels.iter().filter(|&&p| p == [255, 0, 0, 255]).count(), 64, "the rows drawn");
            assert_eq!(pixels.iter().filter(|&&p| p == [0, 255, 0, 255]).count(), 1, "the pixel written");
            assert_eq!(pixels.iter().filter(|&&p| p == [128, 128, 128, 255]).count(), 63, "and what memory held");
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn writes_after_drawing_survive_the_write_back() {
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let registers = target_registers();
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            memory.write(COLOR, &[0x5A; 16]);
            resources.hardware.as_mut().unwrap().sync(&mut memory, COLOR, 8 * 8 * 4).unwrap();
            let mut start = [0u8; 16];
            memory.read(COLOR, &mut start);
            assert_eq!(start, [0x5A; 16], "what was written after the drawing stays");
            assert!(pixels(&mut memory)[4..].iter().all(|&p| p == [255, 0, 0, 255]), "and the drawing is the rest");
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn writes_after_the_drawing_came_down_stay() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let registers = target_registers();
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.sync(&mut memory, COLOR, 16).unwrap();
        memory.write(COLOR, &[0; 16]);
        hardware.sync(&mut memory, COLOR, 8 * 8 * 4).unwrap();
        let mut start = [0xFFu8; 16];
        memory.read(COLOR, &mut start);
        assert_eq!(start, [0; 16], "what the service wrote stays");
        assert!(pixels(&mut memory)[4..].iter().all(|&p| p == [255, 0, 0, 255]), "and the drawing is the rest");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_shades_like_the_cpu() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        let descriptors = [
            0xF | IDENTITY,
            0x8 | IDENTITY,
            0x4 | IDENTITY,
            0x2 | IDENTITY,
            0x1 | IDENTITY,
            0x1 | 0x1B << 5 | 0x55 << 23,
            0x8 | 0xAA << 5,
            0xE | IDENTITY,
            0xF | 0x1B << 5,
        ];
        unit.descriptors[..descriptors.len()].copy_from_slice(&descriptors);
        let op = |opcode: u32, destination: u32, src1: u32, src2: u32, index: u32, descriptor: u32| {
            opcode << 26 | destination << 21 | index << 19 | src1 << 12 | src2 << 7 | descriptor
        };
        let flow = |opcode: u32, condition: u32, destination: u32, count: u32| {
            opcode << 26 | condition << 22 | destination << 10 | count
        };
        let program = [
            op(0x12, 0, 0x02, 0, 0, 1),
            op(0x02, 0, 0x20, 0x00, 1, 1),
            op(0x02, 0, 0x21, 0x00, 1, 2),
            op(0x02, 0, 0x22, 0x00, 1, 3),
            op(0x02, 0, 0x23, 0x00, 1, 4),
            op(0x13, 0x10, 0x2A, 0, 0, 0),
            flow(0x29, 0, 7, 0),
            op(0x00, 0x10, 0x25, 0x10, 3, 0),
            flow(0x27, 0, 10, 1),
            op(0x08, 2, 0x01, 0x10, 0, 0),
            op(0x13, 2, 0x01, 0, 0, 0),
            0x2E << 26 | 2 << 24 | 4 << 21 | 0x28 << 12 | 0x01 << 7,
            flow(0x28, 0b1010, 14, 0),
            0x38 << 26 | 2 << 24 | 0x01 << 17 | 0x29 << 10 | 0x10 << 5 | 5,
            flow(0x24, 0, 20, 3),
            0x22 << 26,
        ];
        unit.program[..program.len()].copy_from_slice(&program);
        unit.program[20] = op(0x0E, 0x11, 0x29, 0, 0, 6);
        unit.program[21] = op(0x08, 0x12, 0x01, 0x11, 0, 8);
        unit.program[22] = op(0x0D, 2, 0x12, 0x10, 0, 7);
        let uniforms = [
            [0.0; 4],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.3, 1.0],
            [0.5, 0.1, 0.2, 0.3],
            [0.2, 0.3, 0.1, 0.3],
            [0.1, 0.2, 0.4, 0.4],
            [0.5, 0.5, 0.0, 0.0],
            [0.3, 0.0, 2.0, 0.0],
            [0.0; 4],
        ];
        unit.float_uniforms[..uniforms.len()].copy_from_slice(&uniforms);
        unit.int_uniforms[0] = [2, 0, 1, 0];
        unit.bool_uniforms = 1;
        unit.prepare();

        let mut registers = target_registers();
        registers[REG_VIEWPORT_XY] = 4 | 6 << 16;
        registers[REG_VIEWPORT_WIDTH] = float24(12.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(12.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 4 << 4 | 1 << 12;
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_DEPTHMAP_ENABLE] = 1;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b101;

        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        let (mut differing, mut drawn, mut deepest) = (0, 0, 0);
        for case in 0..36 {
            let (topology, cull) = (case % 3, case / 3 % 3);
            let clipped = case >= 18;
            let (near, depth_range) = if clipped { (-1.3, 1.6) } else { (-0.7, 0.6) };
            registers[REG_PRIMITIVE_CONFIG] = topology << 8;
            registers[REG_FACE_CULLING] = cull;
            let mut inputs = vec![[shader::ZERO; shader::INPUT_REGISTERS]; 24];
            for input in &mut inputs {
                input[0] = [random() * 2.6 - 1.3, random() * 2.6 - 1.3, random() * depth_range + near, 1.0];
                input[1] = [random(), random(), random(), random()];
                input[2] = [1.0, 0.0, 0.0, 0.0];
            }
            let order: Vec<u32> = (0..12).map(|_| (random() * 24.0) as u32).collect();
            let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: Some(&order) };

            let mut software = ConsoleMemory::default();
            let mut gpu = ConsoleMemory::default();
            for memory in [&mut software, &mut gpu] {
                memory.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
                memory.write(DEPTH, &vec![0xFFu8; (SIZE * SIZE * 4) as usize]);
            }
            rasterize(&registers, &mut software, &mut Resources::default(), vertices);
            rasterize(&registers, &mut gpu, &mut resources, vertices);
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            for i in 0..SIZE * SIZE {
                let (mut a, mut b, mut da, mut db) = ([0u8; 4], [0u8; 4], [0u8; 4], [0u8; 4]);
                software.read(COLOR + i * 4, &mut a);
                gpu.read(COLOR + i * 4, &mut b);
                software.read(DEPTH + i * 4, &mut da);
                gpu.read(DEPTH + i * 4, &mut db);
                drawn += (a != [0; 4]) as u32;
                if a.iter().zip(&b).any(|(a, b)| a.abs_diff(*b) > 3) {
                    differing += 1;
                } else if !clipped {
                    let depth = |d: [u8; 4]| u32::from_le_bytes(d) & 0xFF_FFFF;
                    deepest = deepest.max(depth(da).abs_diff(depth(db)));
                }
            }
        }
        eprintln!("{differing} of {drawn} drawn pixels differ, depth by up to {deepest}");
        assert!(drawn > 2000);
        assert!(differing * 100 < drawn, "{differing} of {drawn} pixels differ");
        assert!(deepest < 1 << 8, "depth differs by {deepest}");
    }

    #[cfg(feature = "vulkan")]
    struct ArrayMemory {
        rest: ConsoleMemory,
        arrays: Vec<u8>,
        sliced: Vec<usize>,
        writes: u64,
        written: Vec<u64>,
    }

    #[cfg(feature = "vulkan")]
    impl ArrayMemory {
        const START: u32 = 0x1400_0000;

        fn new() -> ArrayMemory {
            ArrayMemory { rest: ConsoleMemory::default(), arrays: vec![0; 0x1_0000], sliced: Vec::new(), writes: 0, written: vec![0; 0x100] }
        }

        fn at(&self, addr: u32) -> Option<usize> {
            addr.checked_sub(Self::START).map(|at| at as usize).filter(|&at| at < self.arrays.len())
        }
    }

    #[cfg(feature = "vulkan")]
    impl GpuMemory for ArrayMemory {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            for (i, byte) in out.iter_mut().enumerate() {
                let addr = addr + i as u32;
                *byte = match self.at(addr) {
                    Some(at) => self.arrays[at],
                    None => {
                        let mut byte = [0];
                        self.rest.read(addr, &mut byte);
                        byte[0]
                    }
                };
            }
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            self.writes += 1;
            for (i, &byte) in data.iter().enumerate() {
                let addr = addr + i as u32;
                match self.at(addr) {
                    Some(at) => {
                        self.arrays[at] = byte;
                        self.written[at >> 8] = self.writes;
                    }
                    None => self.rest.write(addr, &[byte]),
                }
            }
        }

        fn translate(&self, paddr: u32) -> u32 {
            self.rest.translate(paddr)
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            let at = self.at(addr)?;
            let end = at.checked_add(len).filter(|&end| end <= self.arrays.len())?;
            self.sliced.push(len);
            Some(&self.arrays[at..end])
        }

        fn watch(&mut self, addr: u32, len: u32) -> Option<u64> {
            let at = self.at(addr)?;
            (at + len as usize <= self.arrays.len()).then_some(self.writes)
        }

        fn unchanged(&mut self, addr: u32, len: u32, watch: u64) -> bool {
            self.at(addr).is_some_and(|at| self.written[at >> 8..(at + len as usize).div_ceil(0x100)].iter().all(|&write| write <= watch))
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn arrays_kept_on_the_gpu_draw_what_memory_has() {
        const SIZE: u32 = 32;
        const BASE: u32 = 0x2000_0000;
        const INDICES: u32 = 0x6000;
        const VERTICES: u32 = 24;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let Some(hardware) = hardware_that_shades_vertices() else { return };
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let op = |opcode: u32, destination: u32, src1: u32, src2: u32| opcode << 26 | destination << 21 | src1 << 12 | src2 << 7;
        let program = [op(0x08, 0x00, 0x20, 0x00), op(0x08, 0x01, 0x21, 0x01), 0x22 << 26];
        unit.program[..program.len()].copy_from_slice(&program);
        unit.float_uniforms[0] = [0.9, 0.9, 1.0, 1.0];
        unit.float_uniforms[1] = [1.0 / 255.0; 4];
        unit.prepare();
        let fixed = [shader::ZERO; 16];
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        registers[REG_ATTRIBUTE_BASE] = BASE >> 3;
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 1;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x10;
        registers[REG_ATTRIBUTE_FORMAT_LOW] = (1 << 2 | 3) | (3 << 2 | 1) << 4;
        registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 28;
        for (i, (offset, stride, id)) in [(0x100u32, 8u32, 0u32), (0x800, 4, 1)].into_iter().enumerate() {
            let at = REG_ATTRIBUTE_LOADER + i * 3;
            registers[at] = offset;
            registers[at + 1] = id;
            registers[at + 2] = stride << 16 | 1 << 28;
        }
        registers[REG_PRIMITIVE_CONFIG] = 1 << 8;
        registers[REG_VERTEX_COUNT] = VERTICES;
        registers[REG_INDEX_ARRAY] = INDICES | 1 << 31;

        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut positions = || -> Vec<u8> {
            (0..VERTICES * 2).flat_map(|_| ((random() & 0xFFFF) as f32 / 65536.0 * 1.8 - 0.9).to_le_bytes()).collect()
        };
        let first = positions();
        let moved = positions();
        let colors: Vec<u8> = (0..VERTICES * 4).map(|i| (i * 37 % 251) as u8).collect();
        let indices: Vec<u8> = (0..VERTICES as u16).flat_map(|i| (i * 7 % VERTICES as u16).to_le_bytes()).collect();
        let (mut decoded, mut raw) = (ConsoleMemory::default(), ArrayMemory::new());
        for (at, bytes) in [(0x100, &first), (0x800, &colors), (INDICES, &indices)] {
            decoded.write(0x1400_0000 + at, bytes);
            raw.write(0x1400_0000 + at, bytes);
        }
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        let mut kept = Vec::new();
        for round in 0..6 {
            if round == 3 {
                decoded.write(0x1400_0000 + 0x100, &moved);
                raw.write(0x1400_0000 + 0x100, &moved);
            }
            decoded.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
            raw.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
            draw(&registers, &unit, &unit, &fixed, &mut decoded, &mut resources, true, None);
            resources.hardware.as_mut().unwrap().flush(&mut decoded).unwrap();
            draw(&registers, &unit, &unit, &fixed, &mut raw, &mut resources, true, None);
            resources.hardware.as_mut().unwrap().flush(&mut raw).unwrap();
            let (mut a, mut b) = (vec![0u8; (SIZE * SIZE * 4) as usize], vec![0u8; (SIZE * SIZE * 4) as usize]);
            decoded.read(COLOR, &mut a);
            raw.read(COLOR, &mut b);
            let drawn = a.chunks(4).filter(|pixel| *pixel != [0; 4]).count();
            assert!(drawn > 50, "round {round}, only {drawn} pixels drawn");
            assert!(a == b, "round {round}: the kept arrays draw differently");
            kept.push(resources.hardware.as_ref().unwrap().heap_used());
        }
        assert_eq!(kept[0], 0);
        assert!(kept[1] > 0);
        assert_eq!((kept[2], kept[3]), (kept[1], kept[1]));
        assert!(kept[4] > kept[3]);
        assert_eq!(kept[5], kept[4]);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_decodes_vertex_arrays_like_the_cpu() {
        for translates in [true, false] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            hardware.set_translates(translates, true);
            gpu_decodes_vertex_arrays_like_the_cpu(hardware);
        }
    }

    #[cfg(feature = "vulkan")]
    fn gpu_decodes_vertex_arrays_like_the_cpu(hardware: hardware::Hardware) {
        const SIZE: u32 = 32;
        const BASE: u32 = 0x2000_0000;
        const INDICES: u32 = 0x6000;
        const VERTICES: u32 = 24;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let op = |opcode: u32, destination: u32, src1: u32, src2: u32| opcode << 26 | destination << 21 | src1 << 12 | src2 << 7;
        let program = [op(0x08, 0x00, 0x20, 0x00), op(0x08, 0x10, 0x21, 0x01), op(0x00, 0x10, 0x22, 0x10), op(0x00, 0x01, 0x10, 0x02), 0x22 << 26];
        unit.program[..program.len()].copy_from_slice(&program);
        unit.prepare();
        let mut fixed = [shader::ZERO; 16];
        fixed[2] = [0.1, -0.05, 0.02, 0.0];

        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        registers[REG_ATTRIBUTE_BASE] = BASE >> 3;
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 2;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x210;

        struct Case {
            loaders: Vec<(u32, u32, Vec<u32>)>,
            position: (u32, u32),
            color: (u32, u32),
            indices: Option<bool>,
            first: u32,
        }
        let cases = [
            Case { loaders: vec![(0x100, 8, vec![0]), (0x800, 4, vec![1])], position: (3, 2), color: (1, 4), indices: Some(true), first: 0 },
            Case { loaders: vec![(0x1001, 9, vec![0, 1, 12])], position: (2, 2), color: (0, 3), indices: Some(false), first: 0 },
            Case { loaders: vec![(0x2003, 3, vec![0]), (0x3002, 10, vec![1])], position: (0, 2), color: (2, 4), indices: None, first: 3 },
            Case { loaders: vec![(0x4001, 13, vec![0]), (0x5002, 6, vec![1])], position: (3, 2), color: (3, 1), indices: Some(true), first: 5 },
            Case { loaders: vec![(0x1001, 9, vec![0, 1, 12])], position: (2, 2), color: (0, 3), indices: Some(false), first: 6 },
        ];
        let mut seed = 11u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        for (number, case) in cases.iter().enumerate() {
            let nibble = |(ty, count): (u32, u32)| (count - 1) << 2 | ty;
            registers[REG_ATTRIBUTE_FORMAT_LOW] = nibble(case.position) | nibble(case.color) << 4;
            registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 18 | 2 << 28;
            for loader in 0..12 {
                let at = REG_ATTRIBUTE_LOADER + loader * 3;
                registers[at..at + 3].fill(0);
            }
            for (i, (offset, stride, entries)) in case.loaders.iter().enumerate() {
                let at = REG_ATTRIBUTE_LOADER + i * 3;
                let packed = entries.iter().enumerate().fold(0u64, |packed, (k, &id)| packed | (id as u64) << (k * 4));
                registers[at] = *offset;
                registers[at + 1] = packed as u32;
                registers[at + 2] = (packed >> 32) as u32 | stride << 16 | (entries.len() as u32) << 28;
            }
            registers[REG_PRIMITIVE_CONFIG] = (number as u32 % 3) << 8;
            registers[REG_VERTEX_COUNT] = VERTICES;
            registers[REG_VERTEX_OFFSET] = case.first;
            registers[REG_INDEX_ARRAY] = INDICES | if case.indices == Some(true) { 1 << 31 } else { 0 };
            let scale = |ty: u32| match ty {
                0 => 1.0 / 128.0,
                1 => 1.0 / 255.0,
                2 => 1.0 / 32768.0,
                _ => 1.0,
            };
            let ps = scale(case.position.0) * 0.9;
            unit.float_uniforms[0] = [ps, ps, 1.0, 1.0];
            let cs = scale(case.color.0) * if matches!(case.color.0, 0 | 2) { 0.5 } else { 1.0 };
            let offset = if matches!(case.color.0, 0 | 2) { 0.5 } else { 0.0 };
            unit.float_uniforms[1] = [cs; 4];
            unit.float_uniforms[2] = [offset; 4];

            let mut bytes = vec![0u8; 0x6000];
            let mut sizes = Vec::new();
            for (offset, stride, entries) in &case.loaders {
                let mut field = 0u32;
                for &id in entries {
                    if id >= 12 {
                        field = field.next_multiple_of(4) + (id - 11) * 4;
                        continue;
                    }
                    let (ty, count) = if id == 0 { case.position } else { case.color };
                    let size: u32 = [1, 1, 2, 4][ty as usize];
                    field = field.next_multiple_of(size);
                    for vertex in 0..case.first + VERTICES + 8 {
                        for component in 0..count {
                            let at = (offset + vertex * stride + field + component * size) as usize;
                            let value = random();
                            let value = if ty == 3 {
                                let float = (value & 0xFFFF) as f32 / 65536.0;
                                (if id == 0 { float * 1.8 - 0.9 } else { float }).to_bits()
                            } else {
                                value
                            };
                            bytes[at..at + size as usize].copy_from_slice(&value.to_le_bytes()[..size as usize]);
                        }
                    }
                    field += size * count;
                }
                sizes.push(field);
            }
            let indices: Vec<u32> = (0..VERTICES).map(|_| case.first + random() % 20).collect();
            let index_bytes: Vec<u8> = match case.indices {
                Some(true) => indices.iter().flat_map(|&index| (index as u16).to_le_bytes()).collect(),
                _ => indices.iter().map(|&index| index as u8).collect(),
            };

            for (flip, cull) in [(1 << 24, 0), (0, 0), (0, 1), (0, 2), (1 << 24, 1)] {
                registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | flip;
                registers[REG_FACE_CULLING] = cull;
                let mut decoded = ConsoleMemory::default();
                let mut raw = ArrayMemory::new();
                decoded.write(0x1400_0000, &bytes);
                decoded.write(0x1400_0000 + INDICES, &index_bytes);
                raw.write(0x1400_0000, &bytes);
                raw.write(0x1400_0000 + INDICES, &index_bytes);
                decoded.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
                raw.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
                let indexed = case.indices.is_some();
                draw(&registers, &unit, &unit, &fixed, &mut decoded, &mut resources, indexed, None);
                resources.hardware.as_mut().unwrap().flush(&mut decoded).unwrap();
                draw(&registers, &unit, &unit, &fixed, &mut raw, &mut resources, indexed, None);
                resources.hardware.as_mut().unwrap().flush(&mut raw).unwrap();
                let span = match indexed {
                    true => indices.iter().max().unwrap() - indices.iter().min().unwrap() + 1,
                    false => VERTICES,
                };
                let whole = ((span - 1) * case.loaders[0].1 + sizes[0]) as usize;
                assert!(raw.sliced.contains(&whole), "case {number}, the arrays went to the GPU as they are");
                let (mut a, mut b) = (vec![0u8; (SIZE * SIZE * 4) as usize], vec![0u8; (SIZE * SIZE * 4) as usize]);
                decoded.read(COLOR, &mut a);
                raw.read(COLOR, &mut b);
                let drawn = a.chunks(4).filter(|pixel| *pixel != [0; 4]).count();
                if cull == 0 {
                    assert!(drawn > 50, "case {number}, only {drawn} pixels drawn");
                }
                assert!(a == b, "case {number}, flip {flip:X}, cull {cull}: the arrays decode differently");
            }
        }
    }

    struct Counted(ConsoleMemory, u64);

    impl GpuMemory for Counted {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            self.0.read(addr, out);
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            self.1 += 1;
            self.0.write(addr, data);
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            self.0.slice(addr, len)
        }

        fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
            self.1 += 1;
            self.0.slice_mut(addr, len)
        }

        fn translate(&self, paddr: u32) -> u32 {
            self.0.translate(paddr)
        }

        fn writes(&self) -> Option<u64> {
            Some(self.1)
        }
    }

    #[test]
    fn draws_handed_out_draw_as_they_would() {
        const SIZE: u32 = 32;
        const BASE: u32 = 0x2000_0000;
        const INDICES: u32 = 0x6000;
        const VERTICES: u32 = 96;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let op = |opcode: u32, destination: u32, src1: u32, src2: u32| opcode << 26 | destination << 21 | src1 << 12 | src2 << 7;
        let program = [op(0x08, 0x00, 0x20, 0x00), op(0x08, 0x01, 0x21, 0x01), 0x22 << 26];
        unit.program[..program.len()].copy_from_slice(&program);
        unit.float_uniforms[0] = [0.9, 0.9, 1.0, 1.0];
        unit.float_uniforms[1] = [1.0 / 255.0; 4];
        unit.prepare();
        let fixed = [shader::ZERO; 16];

        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        registers[REG_ATTRIBUTE_BASE] = BASE >> 3;
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 1;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x10;
        registers[REG_ATTRIBUTE_FORMAT_LOW] = (1 << 2 | 3) | (3 << 2 | 1) << 4;
        registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 28;
        registers[REG_ATTRIBUTE_LOADER] = 0x100;
        registers[REG_ATTRIBUTE_LOADER + 2] = 8 << 16 | 1 << 28;
        registers[REG_ATTRIBUTE_LOADER + 3] = 0x800;
        registers[REG_ATTRIBUTE_LOADER + 4] = 1;
        registers[REG_ATTRIBUTE_LOADER + 5] = 4 << 16 | 1 << 28;
        registers[REG_VERTEX_COUNT] = VERTICES;
        registers[REG_INDEX_ARRAY] = INDICES | 1 << 31;

        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut arrays = vec![0u8; 0x6000 + VERTICES as usize * 2];
        for vertex in 0..40usize {
            for component in 0..2 {
                let position = (random() & 0xFFFF) as f32 / 65536.0 * 1.8 - 0.9;
                arrays[0x100 + vertex * 8 + component * 4..][..4].copy_from_slice(&position.to_le_bytes());
            }
            for component in 0..4 {
                arrays[0x800 + vertex * 4 + component] = random() as u8;
            }
        }
        for index in 0..VERTICES as usize {
            arrays[INDICES as usize + index * 2..][..2].copy_from_slice(&((random() % 40) as u16).to_le_bytes());
        }
        let pixels = |memory: &mut Counted| {
            let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
            memory.read(COLOR, &mut pixels);
            pixels
        };

        for base in [0x0010_0000, BASE] {
            registers[REG_ATTRIBUTE_BASE] = base >> 3;
            let memory = || {
                let mut memory = Counted(ConsoleMemory::default(), 0);
                let at = memory.translate(base);
                memory.0.write(at, &arrays);
                memory
            };
            let alone = |registers: &[u32]| {
                let mut memory = memory();
                draw(registers, &unit, &unit, &fixed, &mut memory, &mut Resources::default(), true, None);
                pixels(&mut memory)
            };
            let mut culled = registers.clone();
            culled[REG_FACE_CULLING] = 1;
            for (drawn, write, holds) in [(&registers, false, true), (&culled, false, false), (&registers, true, false)] {
                let mut memory = memory();
                let handed = hand_out(&registers, &unit, &unit, &fixed, &mut memory, &mut Resources::default(), true).expect("handed out");
                if write {
                    memory.write(0x8000, &[1]);
                }
                assert_eq!(handed.holds(drawn, &unit, &unit, &fixed, memory.writes()), holds);
                draw(drawn, &unit, &unit, &fixed, &mut memory, &mut Resources::default(), true, Some((handed, &VecDeque::new())));
                let (got, expected) = (pixels(&mut memory), alone(drawn));
                assert!(expected.chunks(4).filter(|pixel| *pixel != [0; 4]).count() > 50, "too little drawn to tell");
                assert!(got == expected, "base 0x{base:08X}, a draw that holds {holds} drew differently");
            }
        }
    }

    #[test]
    fn the_pool_does_a_lists_draws_once_told() {
        let seen = || {
            Arc::new(Seen {
                registers: vec![0; 0x300].into(),
                vertex_shader: ShaderUnit::default(),
                geometry_shader: None,
                fixed_attributes: [shader::ZERO; 16],
                view: None,
            })
        };
        let ahead: VecDeque<_> = (0..50).map(|i| (i % 5 != 0).then(|| Handed::new(seen(), None, Fetched::Inputs(Vec::new(), None)))).collect();
        let count = |wanted: fn(&Work) -> bool| ahead.iter().flatten().filter(|handed| wanted(&handed.job.state.lock().unwrap())).count();
        assert_eq!(count(|work| matches!(work, Work::Waiting(_))), 40);
        Handed::start(&ahead);
        let start = std::time::Instant::now();
        while count(|work| matches!(work, Work::Done(_))) < 40 {
            assert!(start.elapsed().as_secs() < 20, "draws left undone");
            std::thread::yield_now();
        }
    }

    #[test]
    #[ignore]
    fn vertex_copy_speed() {
        const BASE: u32 = 0x0010_0000;
        let fixed = [shader::ZERO; 16];
        for vertices in [64u32, 4096] {
            let mut registers = target_registers();
            registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 1;
            registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x10;
            registers[REG_ATTRIBUTE_FORMAT_LOW] = (1 << 2 | 3) | (3 << 2 | 1) << 4;
            registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 28;
            registers[REG_ATTRIBUTE_LOADER + 2] = 8 << 16 | 1 << 28;
            registers[REG_ATTRIBUTE_LOADER + 3] = 0x10000;
            registers[REG_ATTRIBUTE_LOADER + 5] = 4 << 16 | 1 << 28;
            let mut memory = ConsoleMemory::default();
            let at = memory.translate(BASE);
            memory.write(at, &vec![0x3F; 0x20000]);
            let indices: Vec<u8> = (0..vertices * 3 / 2).flat_map(|i| (((i * 7) % vertices) as u16).to_le_bytes()).collect();
            let mut plans = Plans::default();
            let plan = plans.update(&registers, &fixed).clone();
            let (count, range) = (vertices * 3 / 2, (0, vertices - 1));
            let mut times = Vec::new();
            let mut rows = [[[0.0; shader::QUAD]; 4]; shader::INPUT_REGISTERS];
            for _ in 0..5 {
                let start = std::time::Instant::now();
                for _ in 0..1000 {
                    let arrays = plan.copy(&mut memory, BASE, range, count).expect("in one piece");
                    let named = Arc::new(Named::new(indices.clone(), true));
                    let job = Arrays { plan: plan.clone(), indices: Some(named.clone()), first: 0, count, low: range.0, arrays };
                    let unique = &named.names().0;
                    let source = Source::Arrays(&job, unique);
                    for first in (0..unique.len()).step_by(shader::QUAD) {
                        source.load(first, !0, &mut rows);
                        std::hint::black_box(&rows);
                    }
                }
                times.push(start.elapsed());
            }
            times.sort();
            eprintln!("vertex_copy_speed {vertices} vertices: {:?} a draw, median of 5", times[2] / 1000);
        }
    }

    #[test]
    #[ignore]
    fn vertex_work_speed() {
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let mov = |destination: u32, source: u32| 0x13 << 26 | destination << 21 | source << 12;
        unit.program[..3].copy_from_slice(&[mov(0, 0x00), mov(1, 0x01), 0x22 << 26]);
        unit.prepare();
        let mut registers = target_registers();
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        registers[REG_FACE_CULLING] = 2;
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32 * 2.4 - 1.2
        };
        let inputs: Vec<[Vec4; shader::INPUT_REGISTERS]> = (0..4096)
            .map(|k| {
                let mut input = [shader::ZERO; shader::INPUT_REGISTERS];
                let (x, y) = ((k % 64) as f32 / 31.5 - 1.0, (k / 64) as f32 / 31.5 - 1.0);
                input[0] = [x + next() * 0.004, y + next() * 0.004, next() * 0.4 - 0.5, 1.0];
                input[1] = [0.5, 0.25, 1.0, 1.0];
                input
            })
            .collect();
        let order: Vec<u32> = (0..1536)
            .map(|k| k / 63 * 64 + k % 63)
            .flat_map(|v| [v, v + 1, v + 64, v + 1, v + 65, v + 64])
            .collect();
        let viewport = viewport(&registers).expect("a viewport");
        let median = |run: &mut dyn FnMut()| {
            let mut times: Vec<_> = (0..5)
                .map(|_| {
                    let start = std::time::Instant::now();
                    for _ in 0..200 {
                        run();
                    }
                    start.elapsed() / 200
                })
                .collect();
            times.sort();
            times[2]
        };
        let Prepared { mut shaded, mut placement, mut placing, .. } = Prepared::default();
        let shade = median(&mut || {
            process_vertices(&registers, &unit, &unit, Source::Inputs(&inputs), Some(&order), PARALLEL_VERTICES, &mut shaded);
        });
        let place = median(&mut || place(&registers, &shaded, Some(&order), viewport, None, &mut placement, &mut placing));
        std::hint::black_box(&placement);
        eprintln!("vertex_work_speed 4096 vertices: shade {shade:?}, place {place:?} a draw, median of 5");
    }

    #[cfg(feature = "vulkan")]
    struct Random(u64);

    #[cfg(feature = "vulkan")]
    impl Random {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        fn arithmetic(&mut self) -> u32 {
            let (wide, narrow, index, descriptor) = (self.next() % 0x80, self.next() % 0x20, self.next() % 4, 1 + self.next() % 127);
            let destination = if self.next().is_multiple_of(4) { 2 } else { 0x10 + self.next() % 16 };
            let ops = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x12, 0x13];
            match self.next() % 12 {
                0..=7 => ops[(self.next() % ops.len() as u32) as usize] << 26 | destination << 21 | index << 19 | wide << 12 | narrow << 7 | descriptor,
                8 => [0x18, 0x19, 0x1A, 0x1B][(self.next() % 4) as usize] << 26 | destination << 21 | index << 19 | narrow << 14 | wide << 7 | descriptor,
                9 => 0x2E << 26 | (self.next() % 8) << 24 | (self.next() % 8) << 21 | index << 19 | wide << 12 | narrow << 7 | descriptor,
                10 => 0b111 << 29 | destination << 24 | index << 22 | (self.next() % 0x20) << 17 | wide << 10 | narrow << 5 | descriptor & 0x1F,
                _ => 0b110 << 29 | destination << 24 | index << 22 | (self.next() % 0x20) << 17 | narrow << 12 | wide << 5 | descriptor & 0x1F,
            }
        }

        fn condition(&mut self) -> u32 {
            (self.next() % 16) << 22
        }
    }

    #[cfg(feature = "vulkan")]
    const TRANSLATION_SIZE: u32 = 32;

    #[cfg(feature = "vulkan")]
    fn translation_registers() -> Vec<u32> {
        let mut registers = target_registers();
        registers[REG_VIEWPORT_XY] = 4 | 6 << 16;
        registers[REG_VIEWPORT_WIDTH] = float24(12.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(12.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = TRANSLATION_SIZE | ((TRANSLATION_SIZE - 1) << 12) | 1 << 24;
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 4 << 4 | 1 << 12;
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_DEPTHMAP_ENABLE] = 1;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b101;
        registers[REG_PRIMITIVE_CONFIG] = 0;
        registers
    }

    #[cfg(feature = "vulkan")]
    fn random_unit(random: &mut Random, program: impl FnOnce(&mut Random) -> Vec<u32>) -> (ShaderUnit, Vec<u32>) {
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        for descriptor in &mut unit.descriptors[1..] {
            *descriptor = random.next() & 0x7FFF_FFFF;
        }
        for uniform in unit.float_uniforms.iter_mut() {
            *uniform = std::array::from_fn(|_| match random.next() % 30 {
                0 => f32::INFINITY,
                1 => -0.0,
                _ => (random.next() % 2000) as f32 / 1000.0 - 1.0,
            });
        }
        for integer in &mut unit.int_uniforms {
            *integer = [(random.next() % 3) as u8, (random.next() % 8) as u8, (random.next() % 3) as u8, 0];
        }
        unit.bool_uniforms = random.next() as u16;
        let skip = random.next() % 8;
        let mut words: Vec<u32> = (0..skip).map(|_| random.arithmetic()).collect();
        words.extend(program(random).into_iter().map(|word| match word >> 26 {
            0x24..=0x29 | 0x2C | 0x2D => word + (skip << 10),
            _ => word,
        }));
        unit.program[..words.len()].copy_from_slice(&words);
        unit.entry_point = skip;
        unit.prepare();
        (unit, words)
    }

    #[cfg(feature = "vulkan")]
    fn random_inputs(random: &mut Random) -> Vec<[shader::Vec4; shader::INPUT_REGISTERS]> {
        let mut inputs = vec![[shader::ZERO; shader::INPUT_REGISTERS]; 24];
        for input in &mut inputs {
            let mut float = || (random.next() % 2000) as f32 / 1000.0 - 1.0;
            input[0] = [float() * 1.3, float() * 1.3, float() * 0.6 - 0.1, 1.0];
            for register in &mut input[1..] {
                *register = [float(), float(), float(), float()];
            }
        }
        inputs
    }

    #[cfg(feature = "vulkan")]
    fn draw_on_gpu(registers: &[u32], resources: &mut Resources, unit: &ShaderUnit, inputs: &[[shader::Vec4; shader::INPUT_REGISTERS]]) -> Vec<u8> {
        let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
        let mut memory = ConsoleMemory::default();
        memory.write(COLOR, &vec![0u8; bytes]);
        memory.write(DEPTH, &vec![0xFFu8; bytes]);
        let vertices = Vertices::Unshaded { vertex_shader: unit, geometry_shader: unit, inputs, order: None };
        rasterize(registers, &mut memory, resources, vertices);
        resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
        let mut out = vec![0u8; bytes * 2];
        memory.read(COLOR, &mut out[..bytes]);
        memory.read(DEPTH, &mut out[bytes..]);
        out
    }

    #[cfg(feature = "vulkan")]
    fn hardware_that_shades_vertices() -> Option<hardware::Hardware> {
        let hardware = hardware::Hardware::new().ok()?;
        if !hardware.shades() {
            eprintln!("skipped: {} has its vertices shaded on the CPU", hardware.name());
            return None;
        }
        Some(hardware)
    }

    #[cfg(feature = "vulkan")]
    fn draws_like_the_interpreter(cases: u32, least: u32, seed: u64, program: impl Fn(&mut Random) -> Vec<u32>) {
        let (Some(mut translating), Ok(mut interpreting)) = (hardware_that_shades_vertices(), hardware::Hardware::new()) else {
            return;
        };
        translating.set_translates(true, true);
        interpreting.set_translates(false, true);
        let mut random = Random(seed);
        let registers = translation_registers();
        let mut translators = Resources { hardware: Some(translating), ..Default::default() };
        let mut interpreters = Resources { hardware: Some(interpreting), ..Default::default() };
        let mut drawn = 0;
        for case in 0..cases {
            let (unit, program) = random_unit(&mut random, &program);
            if let Err(error) = unit.translate(&output_semantics(&registers)) {
                assert!(error.contains("reachable instructions"), "case {case} not translated, {error}, program {program:08X?}");
            }
            let inputs = random_inputs(&mut random);
            let translated = draw_on_gpu(&registers, &mut translators, &unit, &inputs);
            let interpreted = draw_on_gpu(&registers, &mut interpreters, &unit, &inputs);
            assert!(translated == interpreted, "case {case} draws differently translated, program {program:08X?}");
            let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
            drawn += translated[..bytes].chunks(4).filter(|pixel| *pixel != [0; 4]).count();
        }
        let translations = translators.hardware.as_ref().unwrap().translations();
        eprintln!("{cases} programs, {translations} translated, {drawn} pixels drawn");
        assert!(drawn as u32 > cases * 40, "only {drawn} pixels drawn");
        assert!(translations as u32 >= least, "only {translations} of {cases} programs translated");
        assert_eq!(interpreters.hardware.as_ref().unwrap().translations(), 0);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn geometry_on_the_ends_of_the_z_range_is_drawn() {
        let mut registers = translation_registers();
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let mov = |destination: u32, source: u32| 0x13 << 26 | destination << 21 | source << 12;
        unit.program[..3].copy_from_slice(&[mov(0, 0), mov(2, 1), 0x22 << 26]);
        unit.prepare();
        let hardware = |translates: bool| {
            hardware::Hardware::new().ok().map(|mut hardware| {
                hardware.set_translates(translates, true);
                Resources { hardware: Some(hardware), ..Default::default() }
            })
        };
        let (mut interpreting, mut translating) = (hardware(false), hardware(true));
        let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
        for (z, drawn) in [(-0.5, true), (-1.000005, true), (5e-9, true), (-1.001, false), (1e-6, false)] {
            let inputs: Vec<[shader::Vec4; shader::INPUT_REGISTERS]> = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]
                .into_iter()
                .map(|[x, y]| {
                    let mut input = [shader::ZERO; shader::INPUT_REGISTERS];
                    input[0] = [x, y, z, 1.0];
                    input[1] = [1.0, 0.0, 0.0, 1.0];
                    input
                })
                .collect();
            let mut memory = ConsoleMemory::default();
            memory.write(COLOR, &vec![0u8; bytes]);
            let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: None };
            rasterize(&registers, &mut memory, &mut Resources::default(), vertices);
            let mut software = vec![0u8; bytes];
            memory.read(COLOR, &mut software);
            let red = software.chunks(4).filter(|pixel| ColorFormat::Rgba8.decode(pixel) == [255, 0, 0, 255]).count();
            assert_eq!(red > 0, drawn, "z {z} on the CPU, {red} pixels");
            for resources in [&mut interpreting, &mut translating].into_iter().flatten() {
                let gpu = draw_on_gpu(&registers, resources, &unit, &inputs);
                assert!(gpu[..bytes] == software[..], "z {z} on the GPU draws what the CPU does");
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn programs_translate_while_drawing_goes_on() {
        let (Some(mut translating), Ok(mut interpreting)) = (hardware_that_shades_vertices(), hardware::Hardware::new()) else {
            return;
        };
        translating.set_translates(true, false);
        interpreting.set_translates(false, true);
        let mut random = Random(24);
        let registers = translation_registers();
        let mut translators = Resources { hardware: Some(translating), ..Default::default() };
        let mut interpreters = Resources { hardware: Some(interpreting), ..Default::default() };
        let (unit, _) = random_unit(&mut random, |random| {
            let mut arithmetic = || random.arithmetic();
            vec![
                0x13 << 26,
                0x29 << 26 | 4 << 10,
                0x24 << 26 | 8 << 10 | 2,
                arithmetic(),
                arithmetic(),
                0x27 << 26 | 1 << 22 | 7 << 10,
                arithmetic(),
                0x22 << 26,
                arithmetic(),
                arithmetic(),
            ]
        });
        let inputs = random_inputs(&mut random);
        let started = std::time::Instant::now();
        let mut draws = 0;
        loop {
            let translated = translators.hardware.as_ref().unwrap().translated_pipelines() > 0;
            assert!(draws > 0 || !translated, "the first draw waited for its program to be translated");
            let a = draw_on_gpu(&registers, &mut translators, &unit, &inputs);
            let b = draw_on_gpu(&registers, &mut interpreters, &unit, &inputs);
            assert!(a == b, "draw {draws} differs, translated {translated}");
            draws += 1;
            if translated {
                break;
            }
            assert!(started.elapsed().as_secs() < 60, "the program was never translated");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        eprintln!("translated after {draws} draws, {:?}", started.elapsed());
        let (unit, _) = random_unit(&mut random, |random| {
            std::iter::once(0x13 << 26).chain((0..60).map(|_| random.arithmetic())).chain([0x22 << 26]).collect()
        });
        draw_on_gpu(&registers, &mut translators, &unit, &inputs);
    }

    #[cfg(feature = "vulkan")]
    fn random_fragment_stages(random: &mut Random, registers: &mut [u32], textures: u32) {
        for base in [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            registers[base] = random.next() & 0x0FFF_0FFF;
            registers[base + 1] = random.next() & 0x0077_7FFF;
            registers[base + 2] = (random.next() % 10) | ((random.next() % 10) << 16);
            registers[base + 3] = random.next();
            registers[base + 4] = random.next() & 0x0003_0003;
        }
        registers[0x0E0] = random.next() & 0xFF00;
        registers[0x0FD] = random.next();
        registers[REG_TEXTURE_CONFIG] = random.next() & 0x2307 | (random.next().is_multiple_of(4) as u32) << 10;
        for (unit, base) in TEXTURE_UNIT_BASES.into_iter().enumerate() {
            registers[base] = random.next();
            registers[base + 1] = 8 | 8 << 16;
            registers[base + 2] = (random.next() % 4) << 1 | (random.next() % 4) << 8 | (random.next() % 4) << 12;
            registers[base + 4] = (textures + unit as u32 * 0x100) >> 3;
            registers[if unit == 0 { base + 13 } else { base + 5 }] = 0;
        }
        registers[crate::lighting::REG_ENABLE] = random.next().is_multiple_of(3) as u32;
        registers[REG_ALPHA_TEST] = random.next() & 0xFF71;
        registers[REG_DEPTHMAP_ENABLE] = random.next() & 1;
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn the_generic_fragment_shader_draws_like_the_specialized_ones() {
        let (Ok(mut generic), Ok(specialized)) = (hardware::Hardware::new(), hardware::Hardware::new()) else {
            return;
        };
        generic.set_generic(true);
        const TEXTURES: u32 = 0x8_0000;
        let mut random = Random(25);
        let mut generics = Resources { hardware: Some(generic), ..Default::default() };
        let mut specializeds = Resources { hardware: Some(specialized), ..Default::default() };
        let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
        let (mut drawn, mut differing) = (0, 0);
        for case in 0..180 {
            let mut registers = translation_registers();
            random_fragment_stages(&mut random, &mut registers, TEXTURES);
            let texels: Vec<u8> = (0..0x300).map(|_| random.next() as u8).collect();
            let mut results = Vec::new();
            if case < 120 {
                let triangles: Vec<Vec<Vertex>> = (0..4)
                    .map(|_| {
                        (0..3)
                            .map(|_| {
                                let mut float = || (random.next() % 2000) as f32 / 1000.0 - 1.0;
                                let w = 1.5 + float();
                                Vertex {
                                    clip: [float() * w, float() * w, (float() * 0.5 - 0.5) * w, w],
                                    color: [float().abs(), float().abs(), float().abs(), float().abs()],
                                    texcoords: [[float() * 2.0, float() * 2.0], [float() * 2.0, float() * 2.0], [float() * 2.0, float() * 2.0]],
                                    quaternion: [float(), float(), float(), float()],
                                    view: [float(), float(), float()],
                                    texcoord0_w: 1.0,
                                }
                            })
                            .collect()
                    })
                    .collect();
                for resources in [&mut generics, &mut specializeds] {
                    let mut memory = ConsoleMemory::default();
                    memory.write(COLOR, &vec![0u8; bytes]);
                    memory.write(DEPTH, &vec![0xFFu8; bytes]);
                    memory.write(TEXTURES, &texels);
                    for triangle in &triangles {
                        rasterize_shaded(&registers, &mut memory, resources, triangle);
                    }
                    resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
                    let mut out = vec![0u8; bytes * 2];
                    memory.read(COLOR, &mut out[..bytes]);
                    memory.read(DEPTH, &mut out[bytes..]);
                    results.push(out);
                }
            } else {
                registers[REG_SHADER_OUTPUT_TOTAL] = 6;
                let map = [0x0302_0100, 0x0706_0504, 0x0B0A_0908, 0x1F14_1312, 0x0F0E_0D0C, 0x1F1F_1716];
                registers[REG_SHADER_OUTPUT_MAP..REG_SHADER_OUTPUT_MAP + 6].copy_from_slice(&map);
                registers[REG_VS_OUTPUT_MASK] = 0b11_1111;
                let moves = (0..6).map(|register| 0x13 << 26 | register << 21 | register << 12);
                let (unit, _) = random_unit(&mut random, |_| moves.chain([0x22 << 26]).collect());
                let inputs = random_inputs(&mut random);
                for resources in [&mut generics, &mut specializeds] {
                    let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: None };
                    let mut memory = ConsoleMemory::default();
                    memory.write(COLOR, &vec![0u8; bytes]);
                    memory.write(DEPTH, &vec![0xFFu8; bytes]);
                    memory.write(TEXTURES, &texels);
                    rasterize(&registers, &mut memory, resources, vertices);
                    resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
                    let mut out = vec![0u8; bytes * 2];
                    memory.read(COLOR, &mut out[..bytes]);
                    memory.read(DEPTH, &mut out[bytes..]);
                    results.push(out);
                }
            }
            let coordinates = registers[REG_TEXTURE_CONFIG] & 0x407 != 0;
            let stages: Vec<u32> = [0x0C0, 0x0C1, 0x0C2, 0x0C4, 0x0E0, REG_TEXTURE_CONFIG, REG_ALPHA_TEST].map(|r| registers[r]).to_vec();
            for (i, (a, b)) in results[0].chunks(4).zip(results[1].chunks(4)).enumerate() {
                let apart = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                let allowed = if coordinates && i < bytes / 4 { 1 } else { 0 };
                assert!(apart <= allowed, "case {case}, pixel {i} is {a:?} through the generic shader, {b:?} through its own, {stages:08X?}");
                differing += (apart > 0) as usize;
            }
            drawn += results[0][..bytes].chunks(4).filter(|pixel| *pixel != [0; 4]).count();
        }
        eprintln!("{drawn} pixels drawn, {differing} a step off");
        assert!(drawn > 180 * 40, "only {drawn} pixels drawn");
        assert!(differing * 100 < drawn, "{differing} of {drawn} pixels a step off");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn translated_shaders_draw_like_the_interpreter() {
        draws_like_the_interpreter(200, 200, 21, |random| {
            let length = 4 + random.next() % 28;
            let mut program = vec![0x13 << 26];
            for at in 1..length {
                let forward = at + 1 + random.next() % (length - at);
                let (count, condition) = ((random.next() % 4).min(length - forward), random.condition());
                program.push(match random.next() % 16 {
                    0..=11 => random.arithmetic(),
                    12 => [0x24, 0x25, 0x26, 0x27, 0x28][(random.next() % 5) as usize] << 26 | condition | forward << 10 | count,
                    13 => [0x2C, 0x2D][(random.next() % 2) as usize] << 26 | condition | forward << 10 | count,
                    14 => 0x29 << 26 | (random.next() % 4) << 22 | (at + 1 + random.next() % 3).min(length - 1) << 10,
                    _ => [0x20 << 26, 0x23 << 26 | condition][(random.next() % 2) as usize],
                });
            }
            program.push(0x22 << 26);
            program
        });
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn programs_that_never_end_draw_like_the_interpreter() {
        draws_like_the_interpreter(60, 60, 23, |random| {
            let body = 1 + random.next() % 9;
            let mut program = vec![0x13 << 26];
            program.extend((0..body).map(|_| random.arithmetic()));
            program.push((0x2D << 26) | ((random.next() % 16) << 22) | (1 << 10) | (random.next() % 2));
            program.push(0x22 << 26);
            program
        });
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn subroutines_draw_like_the_interpreter() {
        draws_like_the_interpreter(150, 100, 22, |random| {
            let routines = 1 + random.next() % 5;
            let main = 3 + random.next() % 8;
            let lengths: Vec<u32> = (0..routines).map(|_| 2 + random.next() % 10).collect();
            let starts: Vec<u32> = lengths
                .iter()
                .scan(main + 1, |at, &length| {
                    let start = *at;
                    *at += length;
                    Some(start)
                })
                .collect();
            let call = |random: &mut Random, after: u32| -> Option<u32> {
                let first = starts.iter().position(|&start| start > after)?;
                let routine = first + (random.next() as usize % (starts.len() - first));
                let opcode = [0x24, 0x25, 0x26][(random.next() % 3) as usize];
                Some(opcode << 26 | random.condition() | starts[routine] << 10 | lengths[routine])
            };
            let mut program = vec![0x13 << 26];
            for at in 1..main {
                program.push(match random.next() % 4 {
                    0 => call(random, at).unwrap_or_else(|| random.arithmetic()),
                    _ => random.arithmetic(),
                });
            }
            program.push(0x22 << 26);
            for (&start, &length) in starts.iter().zip(&lengths) {
                let end = start + length;
                let mut looped = 0;
                for at in start..end {
                    let forward = at + 1 + random.next() % (end - at);
                    let count = (random.next() % 3).min(end - forward);
                    let word = match random.next() % 10 {
                        0 if at + 1 < end => {
                            let opcode = [0x27, 0x28][(random.next() % 2) as usize];
                            opcode << 26 | random.condition() | forward << 10 | count
                        }
                        1 if at + 1 < end => [0x2C, 0x2D][(random.next() % 2) as usize] << 26 | random.condition() | forward << 10,
                        2 => call(random, end - 1).unwrap_or_else(|| random.arithmetic()),
                        3 if at + 2 < end && at >= looped => {
                            let last = (at + 1 + random.next() % (end - at - 1)).min(end - 1);
                            looped = last + 1;
                            0x29 << 26 | (random.next() % 4) << 22 | last << 10
                        }
                        4 if at < looped => 0x23 << 26 | random.condition(),
                        _ => random.arithmetic(),
                    };
                    program.push(word);
                }
            }
            program
        });
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn textures_drawn_on_the_gpu_sample_like_memory() {
        for depth in [false, true] {
            textures_drawn_on_the_gpu_sample_like_memory_from(depth);
        }
    }

    #[cfg(feature = "vulkan")]
    fn textures_drawn_on_the_gpu_sample_like_memory_from(depth: bool) {
        let (Ok(first), Ok(second)) = (hardware::Hardware::new(), hardware::Hardware::new()) else { return };
        const SIZE: u32 = 32;
        const TARGET: u32 = 0x10_0000;
        let mut drawing = target_registers();
        drawing[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        drawing[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        drawing[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        if depth {
            drawing[REG_DEPTH_COLOR_MASK] |= 1 << 12;
            drawing[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
            drawing[REG_DEPTHMAP_ENABLE] = 1;
        }
        let mut sampling = target_registers();
        sampling[REG_COLOR_BUFFER_ADDRESS] = TARGET >> 3;
        sampling[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        sampling[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 4.0);
        sampling[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE / 2 - 1) << 12) | 1 << 24;
        sampling[REG_TEXTURE_CONFIG] = 1;
        sampling[REG_TEXTURE0_DIMENSIONS] = (SIZE / 2) | (SIZE << 16);
        let source = if depth { DEPTH } else { COLOR };
        sampling[REG_TEXTURE0_ADDRESS] = (source + 8 * SIZE * 4) >> 3;
        sampling[0x0C0] = 0x3 | (0x3 << 16);
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            sampling[stage] = 0xF | (0xF << 16);
        }

        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let triangles: Vec<Vec<Vertex>> = (0..30)
            .map(|_| {
                let color = [random(), random(), random(), random()];
                (0..3)
                    .map(|_| Vertex {
                        clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -random(), 1.0],
                        color,
                        texcoords: [[0.0; 2]; 3],
                        quaternion: [0.0, 0.0, 0.0, 1.0],
                        view: [0.0; 3],
                        texcoord0_w: 1.0,
                    })
                    .collect()
            })
            .collect();
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();

        let mut results = Vec::new();
        for (hardware, back_first) in [(first, false), (second, true)] {
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            for triangle in &triangles {
                rasterize_shaded(&drawing, &mut memory, &mut resources, triangle);
            }
            if back_first {
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            }
            rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut sampled = vec![0u8; (SIZE * SIZE / 2 * 4) as usize];
            memory.read(TARGET, &mut sampled);
            results.push(sampled);
        }
        assert!(results[0] == results[1], "reading {}", if depth { "depth" } else { "colors" });
        let colors: std::collections::HashSet<&[u8]> = results[0].chunks(4).collect();
        assert!(colors.len() > 8, "only {} colors", colors.len());
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn transfers_on_the_gpu_match_the_cpu() {
        use crate::format::ColorFormat::*;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        const OUTPUT: u32 = 0x10_0000;
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        for input_format in [Rgba8, Rgb565] {
            let mut registers = target_registers();
            registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
            registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
            registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
            registers[REG_COLOR_BUFFER_FORMAT] = input_format.color_buffer_raw() << 16;
            let mut drawn = ConsoleMemory::default();
            for _ in 0..40 {
                let color = [random(), random(), random(), random()];
                let triangle: Vec<Vertex> = (0..3)
                    .map(|_| Vertex {
                        clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -0.5, 1.0],
                        color,
                        texcoords: [[0.0; 2]; 3],
                        quaternion: [0.0, 0.0, 0.0, 1.0],
                        view: [0.0; 3],
                        texcoord0_w: 1.0,
                    })
                    .collect();
                rasterize_shaded(&registers, &mut drawn, &mut resources, &triangle);
            }
            resources.hardware.as_mut().unwrap().flush(&mut drawn).unwrap();
            for output_format in [Rgba8, Rgb8, Rgb565, Rgb5A1, Rgba4] {
                let cases = [(false, 0, false, 0), (true, 0, true, 0), (false, 1, false, 0), (true, 2, false, 0), (false, 0, false, 1), (true, 2, false, 2)];
                for (flip, downscale, tiled, tile_rows) in cases {
                    let hardware = resources.hardware.as_mut().unwrap();
                    let (mut gpu, mut cpu) = (drawn.clone(), drawn.clone());
                    let (scale_x, scale_y) = [(1, 1), (2, 1), (2, 2)][downscale];
                    let input = COLOR + tile_rows * 8 * SIZE * input_format.bytes_per_pixel() as u32;
                    let input_height = SIZE - tile_rows * 8;
                    let (width, height) = (SIZE / scale_x, input_height / scale_y);
                    let transfer = hardware::Transfer {
                        input,
                        output: OUTPUT,
                        input_width: SIZE,
                        output_width: width,
                        output_height: height,
                        copy: (width, height),
                        scale: (scale_x, scale_y),
                        flip,
                        input_linear: false,
                        output_tiled: tiled,
                        input_format,
                        output_format,
                    };
                    assert!(hardware.display_transfer(&mut gpu, &transfer).unwrap());
                    hardware.flush(&mut gpu).unwrap();
                    let flags = flip as u32
                        | (tiled as u32) << 5
                        | (hardware::format_index(input_format) as u32) << 8
                        | (hardware::format_index(output_format) as u32) << 12
                        | (downscale as u32) << 24;
                    let output_size = (width * scale_x) | ((height * scale_y) << 16);
                    let input_size = SIZE | input_height << 16;
                    crate::Gpu::new().display_transfer(&mut cpu, input, OUTPUT, input_size, output_size, flags);
                    let len = (width * height) as usize * output_format.bytes_per_pixel();
                    let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
                    cpu.read(OUTPUT, &mut a);
                    gpu.read(OUTPUT, &mut b);
                    assert!(a == b, "{input_format:?} to {output_format:?}, flip {flip}, downscale {downscale}, rows {tile_rows}");
                    let colors: std::collections::HashSet<&[u8]> = a.chunks(output_format.bytes_per_pixel()).collect();
                    assert!(colors.len() > 8);
                }
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn texture_copies_on_the_gpu_match_the_cpu() {
        use crate::format::ColorFormat::*;
        const OUTPUT: u32 = 0x10_0000;
        const WIDTH: u32 = 64;
        const HEIGHT: u32 = 32;
        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        for scale in [1, 2] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            let scale = hardware.set_scale(scale);
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            for format in [Rgba8, Rgb565] {
                let mut registers = target_registers();
                registers[REG_VIEWPORT_WIDTH] = float24(WIDTH as f32 / 2.0);
                registers[REG_VIEWPORT_HEIGHT] = float24(HEIGHT as f32 / 2.0);
                registers[REG_FRAMEBUFFER_DIMENSIONS] = WIDTH | ((HEIGHT - 1) << 12) | 1 << 24;
                registers[REG_COLOR_BUFFER_FORMAT] = format.color_buffer_raw() << 16;
                registers[REG_DEPTH_BUFFER_ADDRESS] = 0x8_0000 >> 3;
                let tile = 64 * format.bytes_per_pixel() as u32;
                let row = 8 * tile;
                let cases = [
                    (COLOR + row + 2 * tile, 8 * tile, (4 * tile, 4 * tile), (4 * tile, 0)),
                    (COLOR, 12 * tile, (3 * tile, 5 * tile), (3 * tile, 2 * tile)),
                    (COLOR, 4 * row, (0, 0), (0, 0)),
                    (COLOR + row, 2 * row, (2 * tile, 6 * tile), (0, 0)),
                    (COLOR + row, 3 * row, (row, 0), (row, 2 * tile)),
                ];
                let gap = |(line, skip): (u32, u32)| line / 16 | (skip / 16) << 16;
                for (input, size, input_line, output_line) in cases {
                    let lines = if input_line.0 == 0 || output_line.0 == 0 { 1 } else { size / input_line.0 };
                    let len = (size + lines * output_line.1) as usize + 512;
                    let before: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
                    let mut memory = ConsoleMemory::default();
                    memory.write(OUTPUT, &before);
                    for _ in 0..40 {
                        let color = [random(), random(), random(), random()];
                        let (x, y) = ((random() * WIDTH as f32).floor(), (random() * HEIGHT as f32).floor());
                        let (w, h) = ((random() * 24.0).floor() + 1.0, (random() * 16.0).floor() + 1.0);
                        let at = |x: f32, y: f32| Vertex {
                            clip: [x / (WIDTH as f32 / 2.0) - 1.0, y / (HEIGHT as f32 / 2.0) - 1.0, -0.5, 1.0],
                            color,
                            texcoords: [[0.0; 2]; 3],
                            quaternion: [0.0, 0.0, 0.0, 1.0],
                            view: [0.0; 3],
                            texcoord0_w: 1.0,
                        };
                        let (x1, y1) = ((x + w).min(WIDTH as f32), (y + h).min(HEIGHT as f32));
                        rasterize_shaded(&registers, &mut memory, &mut resources, &[at(x, y), at(x1, y), at(x, y1)]);
                        rasterize_shaded(&registers, &mut memory, &mut resources, &[at(x1, y), at(x1, y1), at(x, y1)]);
                    }
                    let hardware = resources.hardware.as_mut().unwrap();
                    let copy = hardware::TileCopy { input, output: OUTPUT, size, input_line, output_line };
                    assert!(hardware.texture_copy(&mut memory, &copy).unwrap(), "{format:?} at {input:X}, scale {scale}");
                    hardware.flush(&mut memory).unwrap();
                    let mut cpu = memory.clone();
                    cpu.write(OUTPUT, &before);
                    crate::Gpu::new().texture_copy(&mut cpu, input, OUTPUT, size, gap(input_line), gap(output_line));
                    let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
                    cpu.read(OUTPUT, &mut a);
                    memory.read(OUTPUT, &mut b);
                    assert!(a == b, "{format:?} at {input:X}, lines {input_line:?} into {output_line:?}, scale {scale}");
                    let colors: std::collections::HashSet<&[u8]> = a[..size as usize].chunks(format.bytes_per_pixel()).collect();
                    assert!(colors.len() > 8, "only {} colors", colors.len());
                }
                let mut memory = ConsoleMemory::default();
                rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
                let hardware = resources.hardware.as_mut().unwrap();
                for (input, input_line, output_line) in [
                    (COLOR, (tile / 2, row - tile / 2), (tile / 2, 0)),
                    (COLOR, (4 * tile, 4 * tile), (2 * tile, 0)),
                    (COLOR + 16, (4 * tile, 4 * tile), (4 * tile, 0)),
                ] {
                    let copy = hardware::TileCopy { input, output: OUTPUT, size: 4 * input_line.0, input_line, output_line };
                    assert!(!hardware.texture_copy(&mut memory, &copy).unwrap(), "{format:?} {input_line:?} into {output_line:?}");
                }
                let copy = hardware::TileCopy { input: COLOR, output: OUTPUT, size: 16 * tile, input_line: (4 * tile, 4 * tile), output_line: (4 * tile, 0) };
                assert!(hardware.texture_copy(&mut memory, &copy).unwrap());
                hardware.flush(&mut memory).unwrap();
            }
        }
    }

    #[test]
    fn both_assemblers_make_the_same_triangles() {
        for topology in 0..4 {
            for count in 0..12 {
                let mut indices = vec![99];
                assemble_into(topology, count, |i| 100 + i as u32, &mut indices);
                let triangles: Vec<u32> =
                    assemble(topology, count).into_iter().flat_map(|(a, b, c)| [a, b, c].map(|i| 100 + i as u32)).collect();
                assert_eq!(indices, triangles, "topology {topology}, {count} vertices");
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_takes_the_triangles_the_assembler_makes() {
        use hardware::{Primitives, RawOrder};
        fn taken(primitives: Primitives) -> Vec<[u32; 3]> {
            let Primitives::Raw { strip, order } = primitives else {
                let Primitives::Triangles(indices) = primitives else { unreachable!() };
                return indices.as_chunks::<3>().0.to_vec();
            };
            let vertex = |i: usize| match order {
                RawOrder::InARow(_) => i as u32,
                RawOrder::Indexed { bytes, short: true, first } => u16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]) as u32 - first,
                RawOrder::Indexed { bytes, short: false, first } => bytes[i] as u32 - first,
            };
            match strip {
                true => (0..order.len().saturating_sub(2)).map(|k| [vertex(k), vertex(k + 1 + k % 2), vertex(k + 2 - k % 2)]).collect(),
                false => (0..order.len() / 3).map(|t| [vertex(3 * t), vertex(3 * t + 1), vertex(3 * t + 2)]).collect(),
            }
        }
        let turned = |[a, b, c]: [u32; 3]| [[a, b, c], [b, c, a], [c, a, b]];
        for topology in 0..4 {
            for count in 0..14 {
                let relative: Vec<u32> = (0..count as u32).map(|i| i * 7 % 5).collect();
                let halves: Vec<u8> = relative.iter().flat_map(|&i| (1000 + i as u16).to_le_bytes()).collect();
                let bytes: Vec<u8> = relative.iter().map(|&i| 100 + i as u8).collect();
                let order: Vec<u32> = (0..count as u32).map(|i| (i * 3) % 4).collect();
                let cases = [
                    ("halfwords", Some(RawOrder::Indexed { bytes: &halves, short: true, first: 1000 }), None, &relative),
                    ("bytes", Some(RawOrder::Indexed { bytes: &bytes, short: false, first: 100 }), None, &relative),
                    ("raw in a row", Some(RawOrder::InARow(count)), None, &(0..count as u32).collect()),
                    ("ordered", None, Some(&order[..]), &order.iter().map(|&i| i as u32).collect()),
                    ("in a row", None, None, &(0..count as u32).collect()),
                ];
                for (name, raw, order, vertices) in cases {
                    let mut expected = Vec::new();
                    assemble_into(topology, count, |i| vertices[i], &mut expected);
                    let mut assembled = vec![99];
                    let primitives = primitives(topology, count, raw, order, &mut assembled);
                    let triangles = taken(primitives);
                    let what = format!("{name}, topology {topology}, {count} vertices");
                    assert_eq!(primitives.triangles(), expected.len() / 3, "{what}");
                    assert_eq!(triangles.len(), expected.len() / 3, "{what}");
                    for (&triangle, &wanted) in triangles.iter().zip(expected.as_chunks::<3>().0) {
                        assert!(turned(triangle).contains(&wanted), "{what}, {triangle:?} for {wanted:?}");
                    }
                    let raw_kept = raw.is_some() && topology != 2;
                    assert_eq!(matches!(primitives, Primitives::Raw { .. }), raw_kept, "{what}");
                }
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn kept_semantics_follow_the_output_registers() {
        let mut seed = 11u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut registers = vec![0u32; 0x300];
        let read: Vec<usize> =
            [REG_SHADER_OUTPUT_TOTAL, REG_VS_OUTPUT_MASK].into_iter().chain(REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END).collect();
        registers[REG_SHADER_OUTPUT_TOTAL] = 7;
        for (i, register) in (REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END).enumerate() {
            registers[register] = u32::from_le_bytes(std::array::from_fn(|c| (i * 4 + c) as u8));
        }
        registers[REG_VS_OUTPUT_MASK] = 0x7F;
        let mut kept = LastSemantics::default();
        for step in 0..2000 {
            let register = match random() % 8 {
                0 => (random() % 0x300) as usize,
                _ => read[(random() as usize) % read.len()],
            };
            registers[register] ^= 1 << (random() % if random() % 4 == 0 { 32 } else { 5 });
            assert_eq!(kept.get(&registers), output_semantics(&registers), "step {step}, register {register:#X}");
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn transfers_out_of_linear_buffers_the_gpu_holds_match_the_cpu() {
        use crate::format::ColorFormat::*;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        const LINEAR: u32 = 0x10_0000;
        const OUTPUT: u32 = 0x18_0000;
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        let mut seed = 13u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        let mut drawn = ConsoleMemory::default();
        for _ in 0..40 {
            let color = [random(), random(), random(), random()];
            let triangle: Vec<Vertex> = (0..3)
                .map(|_| Vertex {
                    clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -0.5, 1.0],
                    color,
                    texcoords: [[0.0; 2]; 3],
                    quaternion: [0.0, 0.0, 0.0, 1.0],
                    view: [0.0; 3],
                    texcoord0_w: 1.0,
                })
                .collect();
            rasterize_shaded(&registers, &mut drawn, &mut resources, &triangle);
        }
        resources.hardware.as_mut().unwrap().flush(&mut drawn).unwrap();
        let flags = |flip: bool, input_linear: bool, output_tiled: bool, input: ColorFormat, output: ColorFormat, downscale: u32| {
            flip as u32
                | (input_linear as u32) << 1
                | ((input_linear != output_tiled) as u32) << 5
                | (hardware::format_index(input) as u32) << 8
                | (hardware::format_index(output) as u32) << 12
                | downscale << 24
        };
        for linear_format in [Rgba8, Rgb565] {
            for output_format in [Rgba8, Rgb565, Rgba4] {
                for (flip, downscale, tiled) in [(false, 0, true), (true, 0, true), (false, 2, true), (true, 1, false)] {
                    let hardware = resources.hardware.as_mut().unwrap();
                    let (mut gpu, mut cpu) = (drawn.clone(), drawn.clone());
                    let (scale_x, scale_y) = [(1, 1), (2, 1), (2, 2)][downscale as usize];
                    let (width, height) = (SIZE / scale_x, SIZE / scale_y);
                    let to_linear = hardware::Transfer {
                        input: COLOR,
                        output: LINEAR,
                        input_width: SIZE,
                        output_width: SIZE,
                        output_height: SIZE,
                        copy: (SIZE, SIZE),
                        scale: (1, 1),
                        flip: false,
                        input_linear: false,
                        output_tiled: false,
                        input_format: Rgba8,
                        output_format: linear_format,
                    };
                    let back = hardware::Transfer {
                        input: LINEAR,
                        output: OUTPUT,
                        output_width: width,
                        output_height: height,
                        copy: (width, height),
                        scale: (scale_x, scale_y),
                        flip,
                        input_linear: true,
                        output_tiled: tiled,
                        input_format: linear_format,
                        output_format,
                        ..to_linear
                    };
                    assert!(hardware.display_transfer(&mut gpu, &to_linear).unwrap());
                    assert!(hardware.display_transfer(&mut gpu, &back).unwrap(), "out of the linear buffer on the GPU");
                    hardware.flush(&mut gpu).unwrap();
                    let mut software = crate::Gpu::new();
                    let size = SIZE | SIZE << 16;
                    software.display_transfer(&mut cpu, COLOR, LINEAR, size, size, flags(false, false, false, Rgba8, linear_format, 0));
                    let output_size = (width * scale_x) | ((height * scale_y) << 16);
                    let back_flags = flags(flip, true, tiled, linear_format, output_format, downscale);
                    software.display_transfer(&mut cpu, LINEAR, OUTPUT, size, output_size, back_flags);
                    let len = (width * height) as usize * output_format.bytes_per_pixel();
                    let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
                    cpu.read(OUTPUT, &mut a);
                    gpu.read(OUTPUT, &mut b);
                    assert!(a == b, "{linear_format:?} to {output_format:?}, flip {flip}, downscale {downscale}, tiled {tiled}");
                    let colors: std::collections::HashSet<&[u8]> = a.chunks(output_format.bytes_per_pixel()).collect();
                    assert!(colors.len() > 8);
                }
            }
        }
        let hardware = resources.hardware.as_mut().unwrap();
        let elsewhere = hardware::Transfer {
            input: 0x0C_0000,
            output: OUTPUT,
            input_width: SIZE,
            output_width: SIZE,
            output_height: SIZE,
            copy: (SIZE, SIZE),
            scale: (1, 1),
            flip: false,
            input_linear: true,
            output_tiled: true,
            input_format: Rgb565,
            output_format: Rgb565,
        };
        assert!(!hardware.display_transfer(&mut drawn.clone(), &elsewhere).unwrap());
        let partial = hardware::Transfer { input: LINEAR, output_height: SIZE - 4, copy: (SIZE, SIZE - 4), ..elsewhere };
        assert!(!hardware.display_transfer(&mut drawn.clone(), &partial).unwrap());
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn a_transfer_reads_the_fill_over_a_linear_buffer_the_gpu_wrote() {
        use crate::format::ColorFormat::*;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        const LINEAR: u32 = 0x10_0000;
        const OUTPUT: u32 = 0x18_0000;
        let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        let mut gpu = ConsoleMemory::default();
        let triangle: Vec<Vertex> = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]
            .into_iter()
            .map(|[x, y]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [0.2, 0.6, 0.9, 1.0],
                texcoords: [[0.0; 2]; 3],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();
        rasterize_shaded(&registers, &mut gpu, &mut resources, &triangle);
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.flush(&mut gpu).unwrap();
        let mut cpu = gpu.clone();
        let pattern: Vec<u8> = [0xFF, 0xFF, 0x00, 0x00].repeat((SIZE * SIZE / 2) as usize);
        let fill = |hardware: &mut hardware::Hardware, memory: &mut ConsoleMemory| {
            hardware.before_fill(memory, LINEAR, pattern.len() as u32, 4).unwrap();
            memory.write(LINEAR, &pattern);
            hardware.filled(LINEAR, &pattern).unwrap();
        };
        let to_linear = hardware::Transfer {
            input: COLOR,
            output: LINEAR,
            input_width: SIZE,
            output_width: SIZE,
            output_height: SIZE,
            copy: (SIZE, SIZE),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: Rgba8,
            output_format: Rgb565,
        };
        let back = hardware::Transfer { input: LINEAR, output: OUTPUT, input_linear: true, output_tiled: true, input_format: Rgb565, ..to_linear };
        fill(hardware, &mut gpu);
        assert!(hardware.display_transfer(&mut gpu, &to_linear).unwrap());
        fill(hardware, &mut gpu);
        assert!(hardware.display_transfer(&mut gpu, &back).unwrap());
        hardware.flush(&mut gpu).unwrap();
        let mut software = crate::Gpu::new();
        cpu.write(LINEAR, &pattern);
        let size = SIZE | SIZE << 16;
        software.display_transfer(&mut cpu, LINEAR, OUTPUT, size, size, 1 << 1 | (hardware::format_index(Rgb565) as u32) << 8 | (hardware::format_index(Rgb565) as u32) << 12);
        let len = (SIZE * SIZE * 2) as usize;
        let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
        cpu.read(OUTPUT, &mut a);
        gpu.read(OUTPUT, &mut b);
        assert!(a == b, "the transfer read what the GPU drew under the fill");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn screens_shown_from_the_gpu_match_the_copies() {
        use crate::format::ColorFormat::Rgba8;
        const SIZE: u32 = 32;
        const OUTPUT: u32 = 0x10_0000;
        for scale in [1, 3, 0] {
            let Ok(copied) = hardware::Hardware::new() else { return };
            let device = hardware::own_device().unwrap();
            let direct = hardware::Hardware::with_device(std::sync::Arc::new(device), true, None).unwrap();
            let mut pictures = Vec::new();
            for mut hardware in [copied, direct] {
                let scale2 = hardware.set_scale(scale);
                let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
                let mut registers = target_registers();
                registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
                registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
                registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
                let mut seed = 11u32;
                let mut random = move || {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) as f32 / (1 << 24) as f32
                };
                let mut memory = ConsoleMemory::default();
                for _ in 0..40 {
                    let color = [random(), random(), random(), 1.0];
                    let triangle: Vec<Vertex> = (0..3)
                        .map(|_| Vertex {
                            clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -0.5, 1.0],
                            color,
                            texcoords: [[0.0; 2]; 3],
                            quaternion: [0.0, 0.0, 0.0, 1.0],
                            view: [0.0; 3],
                            texcoord0_w: 1.0,
                        })
                        .collect();
                    rasterize_shaded(&registers, &mut memory, &mut resources, &triangle);
                }
                let hardware = resources.hardware.as_mut().unwrap();
                let transfer = hardware::Transfer {
                    input: COLOR,
                    output: OUTPUT,
                    input_width: SIZE,
                    output_width: SIZE,
                    output_height: SIZE,
                    copy: (SIZE, SIZE),
                    scale: (1, 1),
                    flip: false,
                    input_linear: false,
                    output_tiled: false,
                    input_format: Rgba8,
                    output_format: Rgba8,
                };
                assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
                let screen = hardware.screen(OUTPUT + 4 * SIZE * 4, (24, 20), SIZE, Rgba8, &[]).expect("drawn on the GPU");
                let picture = match hardware.screen_image(screen).unwrap() {
                    Some(image) => {
                        let (pixels, width) = hardware.upright_pixels(screen, false).unwrap();
                        let height = pixels.len() as u32 / 4 / width;
                        let [x, y, w, h] = image.area.map(f64::from);
                        let [left, top] = [(x * width as f64).round() as usize, (y * height as f64).round() as usize];
                        let [right, bottom] = [((x + w) * width as f64).round() as usize, ((y + h) * height as f64).round() as usize];
                        let [l, t, r, b] = image.bounds.map(f64::from);
                        let half = [0.5 / width as f64, 0.5 / height as f64];
                        assert!((l - x - half[0]).abs() < 1e-6 && (t - y - half[1]).abs() < 1e-6);
                        assert!((x + w - r - half[0]).abs() < 1e-6 && (y + h - b - half[1]).abs() < 1e-6);
                        let width = width as usize;
                        (top..bottom).flat_map(|row| pixels[(row * width + left) * 4..(row * width + right) * 4].to_vec()).collect()
                    }
                    None => hardware.picture(screen).unwrap().expect("copied").0.to_vec(),
                };
                assert_eq!(picture.len(), (20 * 24 * scale2 * scale2) as usize);
                pictures.push(picture);
            }
            let colors: std::collections::HashSet<&[u8]> = pictures[0].chunks(4).collect();
            assert!(colors.len() > 8, "something worth comparing");
            assert!(pictures[0] == pictures[1], "at {scale}x");
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn pictures_in_between_go_into_twins() {
        use crate::format::ColorFormat::Rgba8;
        const SIZE: u32 = 32;
        const OUTPUT: u32 = 0x10_0000;
        let band = |left: f32, color: Vec4| -> Vec<Vertex> {
            [[left, -1.0], [left + 1.0, -1.0], [left, 1.0], [left + 1.0, -1.0], [left + 1.0, 1.0], [left, 1.0]]
                .into_iter()
                .map(|[x, y]| Vertex { clip: [x, y, 0.0, 1.0], color, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 })
                .collect()
        };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: SIZE,
            output_width: SIZE,
            output_height: SIZE,
            copy: (SIZE, SIZE),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: Rgba8,
            output_format: Rgba8,
        };
        let scene = |red: f32, between: Option<f32>| -> Option<(Vec<u8>, Option<Vec<u8>>)> {
            let device = hardware::own_device().ok()?;
            let mut hardware = hardware::Hardware::with_device(std::sync::Arc::new(device), true, None).unwrap();
            hardware.set_twins(between.is_some());
            let mut resources = Resources { hardware: Some(hardware), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let pass = |resources: &mut Resources, pass| resources.hardware.as_mut().unwrap().pass = pass;
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(0.0, BLUE));
            if let Some(between) = between {
                pass(&mut resources, Pass::Twinned);
                rasterize_shaded(&registers, &mut memory, &mut resources, &band(red, RED));
                pass(&mut resources, Pass::Twin);
                rasterize_shaded(&registers, &mut memory, &mut resources, &band(between, RED));
                pass(&mut resources, Pass::Real);
            } else {
                rasterize_shaded(&registers, &mut memory, &mut resources, &band(red, RED));
            }
            rasterize_shaded(&registers, &mut memory, &mut resources, &band(0.5, GREEN));
            let hardware = resources.hardware.as_mut().unwrap();
            assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
            let screen = hardware.screen(OUTPUT, (SIZE, SIZE), SIZE, Rgba8, &[]).expect("drawn on the GPU");
            let (own, _) = hardware.upright_pixels(screen, false).unwrap();
            let twin = between.map(|_| hardware.upright_pixels(screen, true).unwrap().0);
            Some((own, twin))
        };
        let Some((own, Some(between))) = scene(-1.0, Some(-0.5)) else { return };
        let (plain, _) = scene(-1.0, None).unwrap();
        let (halfway, _) = scene(-0.5, None).unwrap();
        let colors: std::collections::HashSet<&[u8]> = own.chunks(4).collect();
        assert_eq!(colors.len(), 3, "the background and both bands");
        assert!(own == plain, "the title's own picture");
        assert!(between == halfway, "the picture in between");
        assert!(own != between);
    }

    #[cfg(feature = "vulkan")]
    struct Occluded {
        resources: Resources,
        memory: ConsoleMemory,
        registers: Vec<u32>,
        scale: u32,
    }

    #[cfg(feature = "vulkan")]
    impl Occluded {
        const COLOR: u32 = 0x10_0000;
        const DEPTH: u32 = 0x20_0000;
        const OUTPUT: u32 = 0x30_0000;
        const FLOOR: Vec4 = [0.8, 0.8, 0.4, 1.0];
        const FRONT: Vec4 = [0.4, 0.8, 0.8, 1.0];

        fn new(samples: u32, scale: u32) -> Option<Occluded> {
            let device = hardware::own_device().ok()?;
            let mut hardware = hardware::Hardware::with_device(std::sync::Arc::new(device), true, None).ok()?;
            hardware.half_step = false;
            hardware.set_scale(scale);
            hardware.set_occlusion(samples, 100);
            let mut registers = target_registers();
            registers[REG_VIEWPORT_WIDTH] = float24(120.0);
            registers[REG_VIEWPORT_HEIGHT] = float24(200.0);
            registers[REG_COLOR_BUFFER_ADDRESS] = Self::COLOR >> 3;
            registers[REG_DEPTH_BUFFER_ADDRESS] = Self::DEPTH >> 3;
            registers[REG_FRAMEBUFFER_DIMENSIONS] = 240 | (399 << 12) | 1 << 24;
            registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
            registers[REG_DEPTHMAP_ENABLE] = 1;
            registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 6 << 4 | 1 << 12;
            let resources = Resources { hardware: Some(hardware), ..Default::default() };
            Some(Occluded { resources, memory: ConsoleMemory::default(), registers, scale: scale.max(1) })
        }

        fn hardware(&mut self) -> &mut hardware::Hardware {
            self.resources.hardware.as_mut().unwrap()
        }

        fn fill(&mut self, addr: u32) {
            let zeros = vec![0; 240 * 400 * 4];
            self.memory.write(addr, &zeros);
            self.hardware().filled(addr, &zeros).unwrap();
        }

        fn quad(points: [[f32; 3]; 4], color: Vec4) -> Vec<Vertex> {
            [0, 1, 2, 0, 2, 3]
                .map(|i| {
                    let [x, y, away] = points[i];
                    let clip = [y / 0.42, x / 0.7, (away - 100.0) / 99.0, away];
                    Vertex { clip, color, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 }
                })
                .to_vec()
        }

        fn draw(&mut self, vertices: &[Vertex]) {
            rasterize_shaded(&self.registers, &mut self.memory, &mut self.resources, vertices);
        }

        fn scene(&mut self, boxed: bool) {
            self.draw(&Self::quad([[-9.0, -1.0, 1.5], [9.0, -1.0, 1.5], [90.0, -1.0, 90.0], [-90.0, -1.0, 90.0]], Self::FLOOR));
            if boxed {
                self.draw(&Self::quad([[-1.0, -1.0, 4.0], [1.0, -1.0, 4.0], [1.0, 0.5, 4.0], [-1.0, 0.5, 4.0]], Self::FRONT));
            }
        }

        fn flat(&mut self) {
            let mut registers = self.registers.clone();
            registers[REG_DEPTH_COLOR_MASK] = 0xF << 8;
            let vertices: Vec<Vertex> = cover(-0.5, BLUE).into_iter().map(|v| Vertex { clip: [v.clip[0] * 0.25 - 0.4, v.clip[1] * 0.25, -0.5, 1.0], ..v }).collect();
            rasterize_shaded(&registers, &mut self.memory, &mut self.resources, &vertices);
        }

        fn show(&mut self) -> (Vec<[u8; 4]>, u32) {
            use crate::format::ColorFormat::Rgba8;
            let transfer = hardware::Transfer {
                input: Self::COLOR,
                output: Self::OUTPUT,
                input_width: 240,
                output_width: 240,
                output_height: 400,
                copy: (240, 400),
                scale: (1, 1),
                flip: false,
                input_linear: false,
                output_tiled: false,
                input_format: Rgba8,
                output_format: Rgba8,
            };
            assert!(self.resources.hardware.as_mut().unwrap().display_transfer(&mut self.memory, &transfer).unwrap());
            let screen = self.hardware().screen(Self::OUTPUT, (240, 400), 240, Rgba8, &[]).expect("drawn on the GPU");
            let (pixels, width) = self.hardware().upright_pixels(screen, false).unwrap();
            assert_eq!(width, 400 * self.scale);
            (pixels.as_chunks::<4>().0.to_vec(), self.hardware().occluded())
        }

        fn frame(&mut self, boxed: bool, flat: bool) -> (Vec<[u8; 4]>, u32) {
            self.fill(Self::COLOR);
            self.fill(Self::DEPTH);
            self.scene(boxed);
            if flat {
                self.flat();
            }
            self.show()
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn filmed_screens_come_later_in_order() {
        use crate::format::ColorFormat::Rgba8;
        for scale in [1, 2, 4] {
            let Some(mut scene) = Occluded::new(0, scale) else { return };
            let cpu = (std::sync::Arc::new(vec![9u8; 16]), 2, 2);
            let (mut shown, mut filmed) = (Vec::new(), Vec::new());
            for at in 0..12u64 {
                if at < 8 {
                    shown.push(scene.frame(at % 2 == 0, at % 3 == 0).0);
                }
                let screen = scene.hardware().screen(Occluded::OUTPUT, (240, 400), 240, Rgba8, &[]).unwrap();
                let image = scene.hardware().screen_image(screen).unwrap().unwrap();
                filmed.extend(scene.hardware().film(at, [Ok(image), Err(cpu.clone())]).unwrap());
                scene.hardware().upright_pixels(screen, false).unwrap();
            }
            assert_eq!(filmed.len(), 11, "at {scale}x");
            for (expected, (at, [top, bottom])) in filmed.into_iter().enumerate() {
                assert_eq!((at, &bottom), (expected as u64, &cpu));
                assert_eq!((top.1, top.2), if scale == 1 { (400, 240) } else { (800, 480) });
                let whole = &shown[(at as usize).min(7)];
                if scale < 4 {
                    assert!(*top.0 == *whole.as_flattened(), "picture {at} at {scale}x");
                } else {
                    for (n, pixel) in top.0.as_chunks::<4>().0.iter().enumerate() {
                        let (x, y) = (n % 800 * 2, n / 800 * 2);
                        for c in 0..3 {
                            let sum: u32 = [0, 1, 1600, 1601].iter().map(|by| u32::from(whole[y * 1600 + x + by][c])).sum();
                            assert!((sum / 4).abs_diff(u32::from(pixel[c])) <= 1, "picture {at} at {x} {y}");
                        }
                    }
                }
            }
            scene.hardware().film_end().unwrap();
            assert_eq!(scene.hardware().film(0, [Err(cpu.clone()), Err(cpu)]).unwrap().map(|filmed| filmed.0), None);
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn occlusion_darkens_contacts_alone() {
        for scale in [1, 3] {
            for samples in [6, 12] {
                let (Some(mut off), Some(mut on)) = (Occluded::new(0, scale), Occluded::new(samples, scale)) else { return };
                let (plain, ran) = off.frame(false, false);
                assert_eq!(ran, 0);
                assert!(on.frame(false, false) == (plain, 1), "a flat floor, {samples} samples at {scale}x");

                let (plain, _) = off.frame(true, false);
                let (seen, ran) = on.frame(true, false);
                assert_eq!(ran, 2);
                if let Some(path) = std::env::var_os("ZAKURO_OCCLUSION_PICTURE") {
                    let file = std::fs::File::create(std::path::Path::new(&path).join(format!("{samples}-{scale}x.png"))).unwrap();
                    let mut encoder = png::Encoder::new(file, 400 * scale, 240 * scale);
                    encoder.set_color(png::ColorType::Rgba);
                    encoder.write_header().unwrap().write_image_data(seen.as_flattened()).unwrap();
                }
                let (width, height, n) = (400 * scale as usize, 240 * scale as usize, scale as usize);
                let front = |x: usize, y: usize| plain[y * width + x][0] == 102;
                let mut darker = 0;
                for y in 0..height {
                    for x in 0..width {
                        let (before, after) = (plain[y * width + x], seen[y * width + x]);
                        assert!(after[..3].iter().zip(&before).all(|(a, b)| a <= b) && after[3] == before[3], "nothing gets lighter");
                        darker += (before[1] - after[1] > 25) as u32;
                        if before != after {
                            let near = 13 * n;
                            let around = |other: bool| (0..=near).any(|d| [(d, 0), (0, d), (d, d)].iter().flat_map(|&(dx, dy)| [(x + dx, y + dy), (x.wrapping_sub(dx), y.wrapping_sub(dy)), (x + dx, y.wrapping_sub(dy)), (x.wrapping_sub(dx), y + dy)]).any(|(x, y)| x < width && y < height && front(x, y) == other));
                            assert!(around(true) && around(false), "{x} {y} away from the contact, {before:?} to {after:?}");
                        }
                    }
                }
                assert!(darker as usize > 200 * n * n, "{darker} pixels darker, {samples} samples at {scale}x");

                let (plain, _) = off.frame(true, true);
                let (over, ran) = on.frame(true, true);
                assert_eq!(ran, 3);
                let blue = |pixel: &[u8; 4]| *pixel == [0, 0, 255, 255];
                assert!(plain.iter().filter(|pixel| blue(pixel)).count() > 1000 * n * n);
                for ((plain, seen), over) in plain.iter().zip(&seen).zip(&over) {
                    assert_eq!(over, if blue(plain) { plain } else { seen });
                }
            }
        }
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn occlusion_leaves_doubtful_frames_alone() {
        let Some(mut on) = Occluded::new(6, 1) else { return };
        let (first, ran) = on.frame(true, true);
        assert_eq!(ran, 1);
        assert!(on.show() == (first.clone(), 1));
        on.scene(true);
        assert_eq!(on.show().1, 1);
        on.fill(Occluded::DEPTH);
        on.scene(true);
        on.flat();
        on.fill(Occluded::DEPTH);
        on.scene(true);
        assert_eq!(on.show().1, 2);
        let own = on.registers.clone();
        on.fill(Occluded::DEPTH);
        for (z, color) in [(-0.2, RED), (-0.6, GREEN)] {
            on.draw(&cover(z, color));
        }
        assert_eq!(on.show().1, 2);
        for (register, value) in [(REG_DEPTHMAP_ENABLE, 0), (REG_VIEWPORT_DEPTH_RANGE, float24(-1.5))] {
            on.fill(Occluded::DEPTH);
            if register == REG_VIEWPORT_DEPTH_RANGE {
                on.scene(false);
            }
            on.registers[register] = value;
            on.scene(true);
            assert_eq!(on.show().1, 2);
            on.registers = own.clone();
        }
        assert!(on.frame(true, true) == (first, 3), "and the next frame has it again");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn occlusion_takes_depth_drawn_over_and_a_turned_test() {
        let Some(mut on) = Occluded::new(6, 1) else { return };
        let own = on.registers.clone();
        on.fill(Occluded::COLOR);
        on.registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 1 << 4 | 1 << 12;
        on.draw(&cover(0.0, RED));
        on.registers = own.clone();
        on.scene(true);
        assert_eq!(on.show().1, 1, "depth started afresh by a draw");

        on.fill(Occluded::DEPTH);
        on.scene(false);
        on.registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 4 << 4;
        on.scene(true);
        on.registers = own;
        on.scene(true);
        assert_eq!(on.show().1, 2, "a test turned within the scene");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn occlusion_darkens_under_the_fog() {
        let Some(mut on) = Occluded::new(12, 1) else { return };
        let (clear, _) = on.frame(true, false);
        let mut off = Occluded::new(0, 1).unwrap();
        let (bare, _) = off.frame(true, false);
        for scene in [&mut on, &mut off] {
            for _ in 0..crate::fog::ENTRIES {
                scene.resources.fog_table.write(&mut scene.registers, 1024 << 13);
            }
            scene.registers[crate::fog::REG_MODE] = 5;
            scene.registers[crate::fog::REG_COLOR] = 0x00C8_C8C8;
        }
        let (fogged, ran) = on.frame(true, false);
        assert_eq!(ran, 2);
        let (plain, _) = off.frame(true, false);
        let mut darker = 0;
        for (((clear, bare), fogged), plain) in clear.iter().zip(&bare).zip(&fogged).zip(&plain) {
            let lost = i32::from(plain[1]) - i32::from(fogged[1]);
            let expected = (i32::from(bare[1]) - i32::from(clear[1])) / 2;
            assert!(lost.abs_diff(expected) <= 2, "{lost} lost under fog, {expected} expected");
            darker += u32::from(lost > 10);
        }
        assert!(darker > 100, "{darker}");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn occlusion_darkens_the_picture_in_between() {
        let Some(mut on) = Occluded::new(12, 1) else { return };
        on.hardware().set_twins(true);
        on.fill(Occluded::COLOR);
        on.fill(Occluded::DEPTH);
        for pass in [Pass::Twinned, Pass::Twin] {
            on.hardware().pass = pass;
            on.draw(&Occluded::quad([[-9.0, -1.0, 1.5], [9.0, -1.0, 1.5], [90.0, -1.0, 90.0], [-90.0, -1.0, 90.0]], Occluded::FLOOR));
        }
        on.hardware().pass = Pass::Real;
        on.draw(&Occluded::quad([[-1.0, -1.0, 4.0], [1.0, -1.0, 4.0], [1.0, 0.5, 4.0], [-1.0, 0.5, 4.0]], Occluded::FRONT));
        on.flat();
        let (own, ran) = on.show();
        let screen = on.hardware().screen(Occluded::OUTPUT, (240, 400), 240, crate::format::ColorFormat::Rgba8, &[]).unwrap();
        let (between, _) = on.hardware().upright_pixels(screen, true).unwrap();
        assert_eq!(ran, 1);
        assert!(own.as_flattened() == between);
        let mut plain = Occluded::new(0, 1).unwrap();
        assert!(own != plain.frame(true, true).0);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    #[ignore = "a measurement"]
    fn occlusion_speed() {
        for scale in [1, 3] {
            for samples in [0, 6, 12] {
                let Some(mut on) = Occluded::new(samples, scale) else { return };
                on.frame(true, true);
                let time = on.hardware().occlusion_time(200);
                eprintln!("{} at {scale}x, {samples} samples: {:.3} ms", on.hardware().name(), time.as_secs_f64() * 1000.0 / 200.0);
            }
        }
    }
}
