pub mod isa;
#[cfg(feature = "jit")]
mod ahead;
mod batch;
#[cfg(feature = "vulkan")]
pub(crate) mod glsl;
#[cfg(feature = "jit")]
pub(crate) mod jit;

use std::sync::Arc;

use isa::{Instruction, OpCode, OperandDescriptor};

pub const PROGRAM_SIZE: usize = 4096;
pub const DESCRIPTOR_SIZE: usize = 128;

const RUN: usize = 64;
const RUNS: usize = (PROGRAM_SIZE + DESCRIPTOR_SIZE) / RUN;
const _: () = assert!(PROGRAM_SIZE.is_multiple_of(RUN) && DESCRIPTOR_SIZE.is_multiple_of(RUN));
pub const FLOAT_UNIFORMS: usize = 96;
pub const INPUT_REGISTERS: usize = 16;
pub const OUTPUT_REGISTERS: usize = 16;
pub const TEMP_REGISTERS: usize = 16;

pub type Vec4 = [f32; 4];

const DECODED_KEPT: usize = 64;

pub const ZERO: Vec4 = [0.0; 4];

pub const TEMP_START: Vec4 = [0.0, 0.0, 0.0, 1.0];

#[derive(Clone)]
pub struct Shared<const N: usize>(Arc<[u32; N]>);

impl<const N: usize> std::ops::Deref for Shared<N> {
    type Target = [u32; N];

    fn deref(&self) -> &[u32; N] {
        &self.0
    }
}

impl<const N: usize> std::ops::DerefMut for Shared<N> {
    fn deref_mut(&mut self) -> &mut [u32; N] {
        Arc::make_mut(&mut self.0)
    }
}

#[derive(Clone)]
pub struct ShaderUnit {
    pub program: Shared<PROGRAM_SIZE>,
    pub descriptors: Shared<DESCRIPTOR_SIZE>,
    pub float_uniforms: Box<[Vec4; FLOAT_UNIFORMS]>,
    pub int_uniforms: [[u8; 4]; 4],
    pub bool_uniforms: u16,
    pub entry_point: u32,

    pub program_write_offset: usize,
    pub descriptor_write_offset: usize,
    float_uniform_index: usize,
    float_uniform_component: usize,
    float_uniform_wide: bool,
    float_uniform_staging: [u32; 4],
    decoded: Option<Arc<Program>>,
    decoded_before: zakuro_common::hash::IntMap<u64, Arc<Program>>,
    hashed: Option<Box<Hashed>>,
}

#[derive(Clone)]
struct Hashed {
    runs: [[u32; RUN]; RUNS],
    hashes: [u64; RUNS],
}

fn mix(hash: u64, word: u64) -> u64 {
    (hash.rotate_left(5) ^ word).wrapping_mul(0x517C_C1B7_2722_0A95)
}

fn run_hash(run: &[u32; RUN]) -> u64 {
    let mut lanes = [0u64; 4];
    for chunk in run.as_chunks::<4>().0 {
        for (lane, &word) in lanes.iter_mut().zip(chunk) {
            *lane = mix(*lane, word as u64);
        }
    }
    lanes.into_iter().fold(0, mix)
}

impl Default for ShaderUnit {
    fn default() -> Self {
        Self::new()
    }
}

impl ShaderUnit {
    pub fn new() -> ShaderUnit {
        ShaderUnit {
            program: Shared(Arc::new([0; PROGRAM_SIZE])),
            descriptors: Shared(Arc::new([0; DESCRIPTOR_SIZE])),
            float_uniforms: Box::new([ZERO; FLOAT_UNIFORMS]),
            int_uniforms: [[0; 4]; 4],
            bool_uniforms: 0,
            entry_point: 0,
            program_write_offset: 0,
            descriptor_write_offset: 0,
            float_uniform_index: 0,
            float_uniform_component: 0,
            float_uniform_wide: false,
            float_uniform_staging: [0; 4],
            decoded: None,
            decoded_before: Default::default(),
            hashed: None,
        }
    }

    pub fn saved(&self) -> crate::state::UnitState {
        crate::state::UnitState {
            program: self.program.to_vec(),
            descriptors: self.descriptors.to_vec(),
            float_uniforms: self.float_uniforms.to_vec(),
            int_uniforms: self.int_uniforms,
            bool_uniforms: self.bool_uniforms,
            entry_point: self.entry_point,
            program_write_offset: self.program_write_offset as u32,
            descriptor_write_offset: self.descriptor_write_offset as u32,
            float_uniform_index: self.float_uniform_index as u32,
            float_uniform_component: self.float_uniform_component as u32,
            float_uniform_wide: self.float_uniform_wide,
            float_uniform_staging: self.float_uniform_staging,
        }
    }

    pub fn restore(&mut self, state: &crate::state::UnitState) -> bool {
        if state.program.len() != PROGRAM_SIZE || state.descriptors.len() != DESCRIPTOR_SIZE || state.float_uniforms.len() != FLOAT_UNIFORMS {
            return false;
        }
        self.program.copy_from_slice(&state.program);
        self.descriptors.copy_from_slice(&state.descriptors);
        self.float_uniforms.copy_from_slice(&state.float_uniforms);
        self.int_uniforms = state.int_uniforms;
        self.bool_uniforms = state.bool_uniforms;
        self.entry_point = state.entry_point;
        self.program_write_offset = state.program_write_offset as usize;
        self.descriptor_write_offset = state.descriptor_write_offset as usize;
        self.float_uniform_index = state.float_uniform_index as usize;
        self.float_uniform_component = state.float_uniform_component as usize;
        self.float_uniform_wide = state.float_uniform_wide;
        self.float_uniform_staging = state.float_uniform_staging;
        self.decoded = None;
        true
    }

    pub fn upload_program(&mut self, word: u32) {
        if self.program_write_offset < PROGRAM_SIZE {
            if self.program[self.program_write_offset] != word {
                self.program[self.program_write_offset] = word;
                self.decoded = None;
            }
            self.program_write_offset += 1;
        }
    }

    pub fn upload_descriptor(&mut self, word: u32) {
        if self.descriptor_write_offset < DESCRIPTOR_SIZE {
            if self.descriptors[self.descriptor_write_offset] != word {
                self.descriptors[self.descriptor_write_offset] = word;
                self.decoded = None;
            }
            self.descriptor_write_offset += 1;
        }
    }

    pub fn prepare(&mut self) {
        if self.decoded.is_some() {
            return;
        }
        let fingerprint = self.fingerprint_again();
        let program = match self.decoded_before.get(&fingerprint) {
            Some(program) => program.clone(),
            None => {
                let program = Arc::new(Program::decode_as(self, fingerprint));
                if self.decoded_before.len() >= DECODED_KEPT {
                    self.decoded_before.clear();
                }
                self.decoded_before.insert(fingerprint, program.clone());
                program
            }
        };
        self.decoded = Some(program);
    }

    pub fn for_draw(&self) -> ShaderUnit {
        ShaderUnit {
            program: self.program.clone(),
            descriptors: self.descriptors.clone(),
            float_uniforms: self.float_uniforms.clone(),
            int_uniforms: self.int_uniforms,
            bool_uniforms: self.bool_uniforms,
            entry_point: self.entry_point,
            program_write_offset: self.program_write_offset,
            descriptor_write_offset: self.descriptor_write_offset,
            float_uniform_index: self.float_uniform_index,
            float_uniform_component: self.float_uniform_component,
            float_uniform_wide: self.float_uniform_wide,
            float_uniform_staging: self.float_uniform_staging,
            decoded: self.decoded.clone(),
            decoded_before: Default::default(),
            hashed: None,
        }
    }

    pub fn runs_like(&self, other: &ShaderUnit) -> bool {
        self.entry_point == other.entry_point
            && self.bool_uniforms == other.bool_uniforms
            && self.int_uniforms == other.int_uniforms
            && self.fingerprint() == other.fingerprint()
            && self.float_uniforms.iter().zip(other.float_uniforms.iter()).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits))
    }

    pub fn inputs_read(&self) -> u16 {
        self.decoded.as_ref().map_or(u16::MAX, |program| program.inputs)
    }

    pub fn fingerprint(&self) -> u64 {
        if let Some(program) = &self.decoded {
            return program.fingerprint;
        }
        self.runs().map(run_hash).fold(0, mix)
    }

    fn runs(&self) -> impl Iterator<Item = &[u32; RUN]> {
        self.program.as_chunks::<RUN>().0.iter().chain(self.descriptors.as_chunks::<RUN>().0)
    }

    fn fingerprint_again(&mut self) -> u64 {
        let mut hashed = self.hashed.take().unwrap_or_else(|| Box::new(Hashed { runs: [[0; RUN]; RUNS], hashes: [run_hash(&[0; RUN]); RUNS] }));
        for ((run, kept), hash) in self.runs().zip(hashed.runs.iter_mut()).zip(hashed.hashes.iter_mut()) {
            if run != kept {
                *kept = *run;
                *hash = run_hash(run);
            }
        }
        let fingerprint = hashed.hashes.iter().fold(0, |all, &hash| mix(all, hash));
        self.hashed = Some(hashed);
        fingerprint
    }

    pub fn set_float_uniform_index(&mut self, raw: u32) {
        self.float_uniform_index = (raw & 0x7F) as usize;
        self.float_uniform_component = 0;
        self.float_uniform_wide = raw & 0x8000_0000 != 0;
    }

    #[inline]
    pub fn upload_float_uniform(&mut self, word: u32) {
        let needed = if self.float_uniform_wide { 4 } else { 3 };
        if self.float_uniform_component < 4 {
            self.float_uniform_staging[self.float_uniform_component] = word;
        }
        self.float_uniform_component += 1;
        if self.float_uniform_component < needed {
            return;
        }
        self.float_uniform_component = 0;
        self.set_float_uniform(self.float_uniform_staging, self.float_uniform_wide);
    }

    pub fn upload_float_uniforms(&mut self, mut words: &[u32]) {
        while self.float_uniform_component != 0 {
            let [word, rest @ ..] = words else {
                return;
            };
            self.upload_float_uniform(*word);
            words = rest;
        }
        let rest = if self.float_uniform_wide {
            self.upload_vectors::<4>(words)
        } else {
            self.upload_vectors::<3>(words)
        };
        for &word in rest {
            self.upload_float_uniform(word);
        }
    }

    #[inline]
    fn upload_vectors<'a, const N: usize>(&mut self, words: &'a [u32]) -> &'a [u32] {
        let (vectors, rest) = words.as_chunks::<N>();
        let mut staged = self.float_uniform_staging;
        for vector in vectors {
            staged[..N].copy_from_slice(vector);
            self.set_float_uniform(staged, N == 4);
        }
        self.float_uniform_staging = staged;
        rest
    }

    #[inline(always)]
    fn set_float_uniform(&mut self, staged: [u32; 4], wide: bool) {
        let value = if wide {
            [
                f32::from_bits(staged[3]),
                f32::from_bits(staged[2]),
                f32::from_bits(staged[1]),
                f32::from_bits(staged[0]),
            ]
        } else {
            [
                isa::decode_float24(staged[2] & 0x00FF_FFFF),
                isa::decode_float24(((staged[1] & 0x0000_FFFF) << 8) | (staged[2] >> 24)),
                isa::decode_float24(((staged[0] & 0x0000_00FF) << 16) | (staged[1] >> 16)),
                isa::decode_float24(staged[0] >> 8),
            ]
        };

        if value.iter().any(|c| c.is_nan()) {
            log::trace!(
                target: "zakuro_gpu::shader::nan",
                "uniform c{} set to NaN {value:?} from {:08X?} ({} bit)",
                self.float_uniform_index,
                staged,
                if wide { 32 } else { 24 },
            );
        }
        if self.float_uniform_index < FLOAT_UNIFORMS {
            self.float_uniforms[self.float_uniform_index] = value;
        }
        self.float_uniform_index += 1;
    }

    #[cfg(test)]
    pub(crate) fn cursors(&self) -> (usize, usize, bool, [u32; 4], Option<u64>, Vec<u64>) {
        let mut decoded_before: Vec<u64> = self.decoded_before.keys().copied().collect();
        decoded_before.sort_unstable();
        (
            self.float_uniform_index,
            self.float_uniform_component,
            self.float_uniform_wide,
            self.float_uniform_staging,
            self.decoded.as_ref().map(|program| program.fingerprint),
            decoded_before,
        )
    }
}

pub struct ShaderState {
    pub input: [Vec4; INPUT_REGISTERS],
    pub output: [Vec4; OUTPUT_REGISTERS],
    temp: [Vec4; TEMP_REGISTERS],
    address: [i32; 3],
    condition: [bool; 2],
    blocks: Vec<Block>,
}

#[derive(Debug, Clone, Copy)]
struct Block {
    end: u32,
    return_address: u32,
    repeat: u32,
    increment: i32,
    start: u32,
    is_loop: bool,
}

impl Default for ShaderState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShaderState {
    pub fn new() -> ShaderState {
        ShaderState {
            input: [ZERO; INPUT_REGISTERS],
            output: [ZERO; OUTPUT_REGISTERS],
            temp: [TEMP_START; TEMP_REGISTERS],
            address: [0; 3],
            condition: [false; 2],
            blocks: Vec::with_capacity(16),
        }
    }

    fn reset(&mut self) {
        self.output = [ZERO; OUTPUT_REGISTERS];
        self.temp = [TEMP_START; TEMP_REGISTERS];
        self.address = [0; 3];
        self.condition = [false; 2];
        self.blocks.clear();
    }

    fn enter(&mut self, start: u32, count: u32, return_address: u32) -> u32 {
        self.blocks.push(Block {
            end: start + count,
            return_address,
            repeat: 0,
            increment: 0,
            start,
            is_loop: false,
        });
        start
    }
}

#[derive(Default)]
pub struct Emitter {
    slots: [[Vec4; OUTPUT_REGISTERS]; 3],
    slot: usize,
    completes_primitive: bool,
    pub triangles: Vec<[[Vec4; OUTPUT_REGISTERS]; 3]>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Operand {
    register: u32,
    swizzle: [u8; 4],
    negate: bool,
    index: u32,
}

#[derive(Debug, Clone, Copy)]
struct Op {
    instruction: Instruction,
    opcode: OpCode,
    destination: u32,
    mask: u32,
    sources: [Operand; 3],
}

impl Op {
    fn decode(instruction: Instruction, descriptors: &[u32; DESCRIPTOR_SIZE]) -> Op {
        let opcode = instruction.opcode();
        let operand = |descriptor: OperandDescriptor, source: u32, register: u32, index: u32| {
            let (swizzle, negate) = descriptor.source(source);
            Operand { register, swizzle, negate, index }
        };
        match opcode {
            OpCode::Mad | OpCode::MadI => {
                let descriptor =
                    OperandDescriptor(descriptors[instruction.mad_descriptor_index() as usize % DESCRIPTOR_SIZE]);
                let (src1, src2, src3) = instruction.mad_sources();
                let index = instruction.mad_address_register_index();
                let (index2, index3) = if opcode == OpCode::MadI { (0, index) } else { (index, 0) };
                Op {
                    instruction,
                    opcode,
                    destination: instruction.mad_destination(),
                    mask: descriptor.destination_mask(),
                    sources: [
                        operand(descriptor, 1, src1, 0),
                        operand(descriptor, 2, src2, index2),
                        operand(descriptor, 3, src3, index3),
                    ],
                }
            }
            _ => {
                let descriptor =
                    OperandDescriptor(descriptors[instruction.descriptor_index() as usize % DESCRIPTOR_SIZE]);
                let (src1, src2) = instruction.sources();
                let index = instruction.address_register_index();
                let (index1, index2) = if opcode.is_inverted() { (0, index) } else { (index, 0) };
                Op {
                    instruction,
                    opcode,
                    destination: instruction.destination(),
                    mask: descriptor.destination_mask(),
                    sources: [
                        operand(descriptor, 1, src1, index1),
                        operand(descriptor, 2, src2, index2),
                        Operand::default(),
                    ],
                }
            }
        }
    }
}

pub struct Program {
    ops: Box<[Op]>,
    inputs: u16,
    outputs: u16,
    fingerprint: u64,
    code_keys: std::sync::Mutex<Vec<(u32, Option<u64>)>>,
}

impl Program {
    pub(crate) fn from_saved(program: &[u32], descriptors: &[u32]) -> Program {
        let mut unit = ShaderUnit::new();
        unit.program[..program.len().min(PROGRAM_SIZE)].copy_from_slice(&program[..program.len().min(PROGRAM_SIZE)]);
        unit.descriptors[..descriptors.len().min(DESCRIPTOR_SIZE)].copy_from_slice(&descriptors[..descriptors.len().min(DESCRIPTOR_SIZE)]);
        Program::decode(&unit)
    }

    fn decode(unit: &ShaderUnit) -> Program {
        Program::decode_as(unit, unit.fingerprint())
    }

    fn decode_as(unit: &ShaderUnit, fingerprint: u64) -> Program {
        let ops: Box<[Op]> = unit.program.iter().map(|&word| Op::decode(Instruction(word), &unit.descriptors)).collect();
        let (mut inputs, mut outputs) = (0u16, 0u16);
        for op in ops.iter() {
            let sources = match op.opcode {
                OpCode::Mad | OpCode::MadI => 3,
                OpCode::Mova | OpCode::Cmp => 2,
                opcode if opcode.writes() => 2,
                _ => continue,
            };
            for source in &op.sources[..sources] {
                if source.register < 0x10 {
                    inputs |= 1 << source.register;
                }
            }
            if op.opcode.writes() && op.destination < 0x10 {
                outputs |= 1 << op.destination;
            }
        }
        Program { ops, inputs, outputs, fingerprint, code_keys: Default::default() }
    }
}

fn if_ranges(pc: u32, destination: u32, count: u32) -> ((u32, u32), (u32, u32), u32) {
    let then_end = (pc + 1) + (destination - (pc + 1).min(destination));
    ((pc + 1, then_end), (destination, destination + count), destination + count)
}

impl Program {
    pub(crate) fn uniforms_feeding(&self, entry: u32, outputs: u16) -> (u128, u128) {
        let reached = self.reached(entry);
        let mut wanted = outputs as u32;
        let (mut uniforms, mut indexed) = (0u128, 0u128);
        loop {
            let before = (wanted, uniforms, indexed);
            for op in self.ops.iter().zip(&reached).filter(|&(_, &reached)| reached).map(|(op, _)| op) {
                let sources = match op.opcode {
                    OpCode::Mad | OpCode::MadI => 3,
                    OpCode::Mov | OpCode::Rcp | OpCode::Rsq | OpCode::Ex2 | OpCode::Lg2 | OpCode::Flr | OpCode::LitP => 1,
                    opcode if opcode.writes() => 2,
                    _ => continue,
                };
                if op.destination >= 0x20 || wanted & (1 << op.destination) == 0 {
                    continue;
                }
                for source in &op.sources[..sources] {
                    match source.register {
                        0x10..=0x1F => wanted |= 1 << source.register,
                        0x20..=0x7F if source.index != 0 => indexed |= !0 << (source.register - 0x20),
                        0x20..=0x7F => uniforms |= 1 << (source.register - 0x20),
                        _ => {}
                    }
                }
            }
            if (wanted, uniforms, indexed) == before {
                let all = (1 << FLOAT_UNIFORMS) - 1;
                return (uniforms & all, indexed & all);
            }
        }
    }

    pub fn code_key(&self, entry: u32) -> Option<u64> {
        let mut known = self.code_keys.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(&(_, key)) = known.iter().find(|&&(at, _)| at == entry) {
            return key;
        }
        let key = self.reached_in_whole_blocks(entry).map(|reached| self.hash_of(&reached));
        known.push((entry, key));
        key
    }

    fn hash_of(&self, reached: &[bool]) -> u64 {
        let mut hash = 0;
        for (pc, op) in self.ops.iter().enumerate().filter(|&(pc, _)| reached[pc]) {
            hash = mix(hash, (pc as u64) << 32 | u64::from(op.instruction.0));
            let reads_descriptor = op.opcode.writes() || matches!(op.opcode, OpCode::Mova | OpCode::Cmp | OpCode::Unknown(_));
            if reads_descriptor {
                hash = mix(hash, u64::from(op.mask));
                for source in &op.sources {
                    let swizzle = source.swizzle.iter().fold(0, |all, &component| all << 8 | u64::from(component));
                    hash = mix(hash, swizzle << 1 | u64::from(source.negate));
                }
            }
        }
        hash
    }

    fn reached_in_whole_blocks(&self, entry: u32) -> Option<Vec<bool>> {
        let size = self.ops.len() as u32;
        let mut reached = vec![false; self.ops.len()];
        let mut walked = std::collections::HashSet::new();
        let mut ranges = vec![(entry, size, false)];
        while let Some((start, end, in_loop)) = ranges.pop() {
            if !walked.insert((start, end, in_loop)) {
                continue;
            }
            let mut pc = start;
            while pc < end && pc < size {
                reached[pc as usize] = true;
                let op = &self.ops[pc as usize];
                let (destination, count) = op.instruction.flow_target();
                let mut next = pc + 1;
                match op.opcode {
                    OpCode::End => break,
                    OpCode::Call | OpCode::CallC | OpCode::CallU => ranges.push((destination, destination + count, in_loop)),
                    OpCode::JmpC | OpCode::JmpU if destination <= end => ranges.push((destination, end, in_loop)),
                    OpCode::IfC | OpCode::IfU if destination >= next && destination + count <= end => {
                        ranges.extend([(next, destination, in_loop), (destination, destination + count, in_loop)]);
                        next = destination + count;
                    }
                    OpCode::Loop if destination >= next && destination < end => {
                        ranges.push((next, destination + 1, true));
                        next = destination + 1;
                    }
                    OpCode::Break | OpCode::BreakC if in_loop => {}
                    OpCode::JmpC | OpCode::JmpU | OpCode::IfC | OpCode::IfU | OpCode::Loop | OpCode::Break | OpCode::BreakC => return None,
                    _ => {}
                }
                pc = next;
            }
        }
        Some(reached)
    }

    fn reached(&self, entry: u32) -> Vec<bool> {
        let mut reached = vec![false; self.ops.len()];
        let mut walked = std::collections::HashSet::new();
        let mut ranges = vec![(entry, self.ops.len() as u32)];
        while let Some((start, end)) = ranges.pop() {
            if !walked.insert((start, end)) {
                continue;
            }
            let mut pc = start;
            while pc < end && (pc as usize) < self.ops.len() {
                reached[pc as usize] = true;
                let op = &self.ops[pc as usize];
                let (destination, count) = op.instruction.flow_target();
                match op.opcode {
                    OpCode::End => break,
                    OpCode::Call | OpCode::CallC | OpCode::CallU => ranges.push((destination, destination + count)),
                    OpCode::JmpC | OpCode::JmpU => ranges.push((destination, end)),
                    OpCode::IfC | OpCode::IfU => {
                        let (then, otherwise, next) = if_ranges(pc, destination, count);
                        ranges.extend([then, otherwise]);
                        if next <= pc {
                            break;
                        }
                        pc = next;
                        continue;
                    }
                    OpCode::Loop => {
                        ranges.push((pc + 1, destination + 1));
                        if destination < pc {
                            break;
                        }
                        pc = destination + 1;
                        continue;
                    }
                    _ => {}
                }
                pc += 1;
            }
        }
        reached
    }
}

impl ShaderUnit {
    pub(crate) fn uniforms_feeding(&self, outputs: u16, coordinates: u16) -> (u128, u128) {
        let Some(program) = &self.decoded else { return ((1 << FLOAT_UNIFORMS) - 1, 0) };
        let (direct, indexed) = program.uniforms_feeding(self.entry_point, outputs);
        let (textured, textured_indexed) = program.uniforms_feeding(self.entry_point, coordinates);
        let own = direct | (indexed & !(textured | textured_indexed));
        (own, indexed & textured_indexed & !textured & !own)
    }
}

pub const QUAD: usize = 4;
pub type Rows = [[[f32; QUAD]; 4]; 16];

fn registers(mut mask: u16) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let register = (mask != 0).then(|| mask.trailing_zeros() as usize)?;
        mask &= mask - 1;
        Some(register)
    })
}

pub fn to_rows(read: u16, vertices: &[[Vec4; INPUT_REGISTERS]], rows: &mut Rows) {
    let last = vertices.len() - 1;
    let vertices: [&[Vec4; INPUT_REGISTERS]; QUAD] = std::array::from_fn(|lane| &vertices[lane.min(last)]);
    for register in registers(read) {
        for (component, row) in rows[register].iter_mut().enumerate() {
            *row = vertices.map(|vertex| vertex[register][component]);
        }
    }
}

fn from_rows(written: u16, rows: &Rows, vertices: &mut [[Vec4; OUTPUT_REGISTERS]]) {
    for register in registers(written) {
        for (lane, vertex) in vertices.iter_mut().enumerate().take(QUAD) {
            vertex[register] = std::array::from_fn(|component| rows[register][component][lane]);
        }
    }
}

pub fn run_quads(
    unit: &ShaderUnit,
    start: &[Vec4; INPUT_REGISTERS],
    count: usize,
    mut load: impl FnMut(usize, u16, &mut Rows),
    mut store: impl FnMut(usize, u16, &Rows),
) {
    let decoded;
    let program = match &unit.decoded {
        Some(program) => program.as_ref(),
        None => {
            decoded = Program::decode(unit);
            &decoded
        }
    };
    let trace_nan = log::log_enabled!(target: "zakuro_gpu::shader::nan", log::Level::Trace);
    let (mut blocks, mut forks) = (Vec::with_capacity(16), Vec::new());
    #[cfg(feature = "jit")]
    if let Some(compiled) = unit.decoded.as_ref().filter(|_| !trace_nan).and_then(|program| jit::compiled(unit, program)) {
        let mut uniforms = None;
        jit::run_quads(&compiled, unit, program, start, count, load, store, |inputs, outputs| {
            let uniforms = uniforms.get_or_insert_with(|| batch::Uniforms::new(unit));
            run_rows(unit, uniforms, program, inputs, outputs, &mut blocks, &mut forks);
        });
        return;
    }
    #[cfg(feature = "jit")]
    if jit::pending(unit, program) {
        count_waiting(count);
    }
    let mut state = ShaderState::new();
    let uniforms = batch::Uniforms::new(unit);
    let mut rows = start.map(|register| register.map(|component| [component; QUAD]));
    let mut inputs = [*start; batch::LANES];
    for first in (0..count).step_by(batch::LANES) {
        let there = (count - first).min(batch::LANES);
        for (quad, inputs) in inputs.chunks_mut(QUAD).enumerate().take(there.div_ceil(QUAD)) {
            load(first + quad * QUAD, program.inputs, &mut rows);
            from_rows(program.inputs, &rows, inputs);
        }
        let mut outputs = [[ZERO; OUTPUT_REGISTERS]; batch::LANES];
        if trace_nan {
            for (input, output) in inputs.iter().zip(&mut outputs).take(there) {
                state.input = *input;
                execute(unit, program, &mut state, None);
                *output = state.output;
            }
        } else {
            batch::run(unit, &uniforms, program, &inputs[..there], &mut outputs[..there], &mut blocks, &mut forks);
        }
        for (quad, outputs) in outputs.chunks(QUAD).enumerate().take(there.div_ceil(QUAD)) {
            let mut rows = [[[0.0; QUAD]; 4]; OUTPUT_REGISTERS];
            let written = if trace_nan { !0 } else { program.outputs };
            to_rows(written, outputs, &mut rows);
            store(first + quad * QUAD, written, &rows);
        }
    }
}

#[cfg(feature = "jit")]
fn count_waiting(vertices: usize) {
    let batches = vertices.div_ceil(batch::LANES) as u64;
    crate::count(5, batches);
    crate::count_compile_work(crate::WAITING_BATCHES, batches);
}

#[cfg(feature = "jit")]
fn run_rows(
    unit: &ShaderUnit,
    uniforms: &batch::Uniforms,
    program: &Program,
    inputs: &Rows,
    outputs: &mut Rows,
    blocks: &mut Vec<Block>,
    forks: &mut Vec<batch::Fork>,
) {
    let mut vertices = [[ZERO; INPUT_REGISTERS]; QUAD];
    from_rows(program.inputs, inputs, &mut vertices);
    let mut shaded = [[ZERO; OUTPUT_REGISTERS]; QUAD];
    batch::run(unit, uniforms, program, &vertices, &mut shaded, blocks, forks);
    to_rows(program.outputs, &shaded, outputs);
}

pub fn run_vertices(unit: &ShaderUnit, inputs: &[[Vec4; INPUT_REGISTERS]]) -> Vec<[Vec4; OUTPUT_REGISTERS]> {
    let mut outputs = vec![[ZERO; OUTPUT_REGISTERS]; inputs.len()];
    run_quads(
        unit,
        &[ZERO; INPUT_REGISTERS],
        inputs.len(),
        |first, read, rows| to_rows(read, &inputs[first..], rows),
        |first, written, rows| from_rows(written, rows, &mut outputs[first..]),
    );
    outputs
}

pub fn run(unit: &ShaderUnit, state: &mut ShaderState) {
    match &unit.decoded {
        Some(program) => execute(unit, program, state, None),
        None => execute(unit, &Program::decode(unit), state, None),
    }
}

pub fn run_geometry_many(unit: &ShaderUnit, inputs: &[[Vec4; INPUT_REGISTERS]]) -> Vec<Vec<batch::Triangle>> {
    let decoded;
    let program = match &unit.decoded {
        Some(program) => program.as_ref(),
        None => {
            decoded = Program::decode(unit);
            &decoded
        }
    };
    let trace_nan = log::log_enabled!(target: "zakuro_gpu::shader::nan", log::Level::Trace);
    let mut triangles = Vec::with_capacity(inputs.len());
    let (mut blocks, mut forks) = (Vec::with_capacity(16), Vec::new());
    #[cfg(feature = "jit")]
    if let Some(compiled) = unit.decoded.as_ref().filter(|_| !trace_nan).and_then(|program| jit::compiled(unit, program)) {
        let mut uniforms = None;
        jit::run_geometry(&compiled, unit, program, inputs, &mut triangles, |inputs, triangles| {
            let uniforms = uniforms.get_or_insert_with(|| batch::Uniforms::new(unit));
            let mut emitters = batch::Emitters::new();
            batch::run_geometry(unit, uniforms, program, inputs, &mut emitters, &mut blocks, &mut forks);
            triangles.extend(emitters.triangles.into_iter().take(inputs.len()));
        });
        return triangles;
    }
    #[cfg(feature = "jit")]
    if jit::pending(unit, program) {
        count_waiting(inputs.len());
    }
    let uniforms = batch::Uniforms::new(unit);
    for inputs in inputs.chunks(batch::LANES) {
        if trace_nan {
            for input in inputs {
                let mut state = ShaderState::new();
                state.input = *input;
                let mut emitter = Emitter::default();
                execute(unit, program, &mut state, Some(&mut emitter));
                triangles.push(emitter.triangles);
            }
            continue;
        }
        let mut emitters = batch::Emitters::new();
        batch::run_geometry(unit, &uniforms, program, inputs, &mut emitters, &mut blocks, &mut forks);
        triangles.extend(emitters.triangles.into_iter().take(inputs.len()));
    }
    triangles
}

pub fn run_geometry(unit: &ShaderUnit, state: &mut ShaderState, emitter: &mut Emitter) {
    match &unit.decoded {
        Some(program) => execute(unit, program, state, Some(emitter)),
        None => execute(unit, &Program::decode(unit), state, Some(emitter)),
    }
}

fn execute(unit: &ShaderUnit, program: &Program, state: &mut ShaderState, mut emitter: Option<&mut Emitter>) {
    state.reset();
    let trace_nan = log::log_enabled!(target: "zakuro_gpu::shader::nan", log::Level::Trace);
    let mut nan_reported = false;
    let mut pc = unit.entry_point;
    let mut budget = 0u32;

    loop {
        while let Some(top) = state.blocks.last_mut() {
            if pc != top.end {
                break;
            }
            state.address[2] = state.address[2].wrapping_add(top.increment);
            if top.repeat == 0 {
                pc = top.return_address;
                state.blocks.pop();
            } else {
                top.repeat -= 1;
                pc = top.start;
            }
        }

        if pc as usize >= PROGRAM_SIZE || budget >= 0x10000 {
            break;
        }
        budget += 1;

        let op = &program.ops[pc as usize];
        let instruction = op.instruction;
        let mut next = pc + 1;

        match op.opcode {
            OpCode::End => break,
            OpCode::Nop => {}
            OpCode::SetEmit => {
                if let Some(emitter) = emitter.as_deref_mut() {
                    emitter.slot = instruction.emit_vertex().min(2);
                    emitter.completes_primitive = instruction.emit_primitive();
                }
            }
            OpCode::Emit => {
                if let Some(emitter) = emitter.as_deref_mut() {
                    emitter.slots[emitter.slot] = state.output;
                    if emitter.completes_primitive {
                        emitter.triangles.push(emitter.slots);
                    }
                }
            }

            OpCode::Mad | OpCode::MadI => {
                let operands = (trace_nan && !nan_reported).then(|| operand_values(unit, state, instruction));
                multiply_add(unit, state, op);
                if let Some(operands) = operands {
                    nan_reported = report_nan(state, pc, instruction, &operands);
                }
            }

            OpCode::Call | OpCode::CallU | OpCode::CallC => {
                let (destination, count) = instruction.flow_target();
                if flow_condition(unit, state, instruction) {
                    next = state.enter(destination, count, pc + 1);
                }
            }
            OpCode::JmpC | OpCode::JmpU => {
                if flow_condition(unit, state, instruction) {
                    next = instruction.flow_target().0;
                }
            }
            OpCode::IfC | OpCode::IfU => {
                let (destination, count) = instruction.flow_target();
                next = if flow_condition(unit, state, instruction) {
                    state.enter(pc + 1, destination - (pc + 1).min(destination), destination + count)
                } else {
                    state.enter(destination, count, destination + count)
                };
            }
            OpCode::Loop => {
                let integers = unit.int_uniforms[instruction.integer_index() as usize & 3];
                let (last, _) = instruction.flow_target();
                state.address[2] = integers[1] as i32;
                state.blocks.push(Block {
                    end: last + 1,
                    return_address: last + 1,
                    repeat: integers[0] as u32,
                    increment: integers[2] as i8 as i32,
                    start: pc + 1,
                    is_loop: true,
                });
            }
            OpCode::Break | OpCode::BreakC => {
                if instruction.opcode() == OpCode::Break
                    || flow_condition(unit, state, instruction)
                {
                    while let Some(block) = state.blocks.pop() {
                        if block.is_loop {
                            next = block.return_address;
                            break;
                        }
                    }
                }
            }

            _ => {
                let operands = (trace_nan && !nan_reported).then(|| operand_values(unit, state, instruction));
                arithmetic(unit, state, op);
                if let Some(operands) = operands {
                    nan_reported = report_nan(state, pc, instruction, &operands);
                }
            }
        }

        pc = next;
    }
}

fn operand_values(unit: &ShaderUnit, state: &ShaderState, instruction: Instruction) -> Vec<(u32, Vec4)> {
    let registers: Vec<u32> = match instruction.opcode() {
        OpCode::Mad | OpCode::MadI => {
            let (a, b, c) = instruction.mad_sources();
            vec![a, b, c]
        }
        _ => {
            let (a, b) = instruction.sources();
            vec![a, b]
        }
    };
    registers
        .into_iter()
        .map(|register| (register, source_value(unit, state, register)))
        .collect()
}

fn report_nan(state: &ShaderState, pc: u32, instruction: Instruction, operands: &[(u32, Vec4)]) -> bool {
    let nan = |v: &Vec4| v.iter().any(|c| c.is_nan());
    if !state.temp.iter().chain(state.output.iter()).any(nan) {
        return false;
    }
    log::trace!(
        target: "zakuro_gpu::shader::nan",
        "first NaN at pc {pc}: 0x{:08X} {:?}, operands {operands:?}, address registers {:?}, \
         temporaries {:?}",
        instruction.0,
        instruction.opcode(),
        state.address,
        state.temp,
    );
    true
}

fn indexed(state: &ShaderState, register: u32, index: u32) -> u32 {
    if register < 0x20 || index == 0 {
        return register;
    }
    let offset = state.address[(index - 1) as usize % 3];
    let uniform = (register as i32 - 0x20).wrapping_add(offset);
    if (0..FLOAT_UNIFORMS as i32).contains(&uniform) {
        uniform as u32 + 0x20
    } else {
        u32::MAX
    }
}

fn source_value(unit: &ShaderUnit, state: &ShaderState, register: u32) -> Vec4 {
    match register {
        0x00..=0x0F => state.input[register as usize],
        0x10..=0x1F => state.temp[(register - 0x10) as usize],
        _ => unit
            .float_uniforms
            .get(register.wrapping_sub(0x20) as usize)
            .copied()
            .unwrap_or(ZERO),
    }
}

#[inline]
fn operand(unit: &ShaderUnit, state: &ShaderState, operand: &Operand) -> Vec4 {
    let register = indexed(state, operand.register, operand.index);
    let value = source_value(unit, state, register);
    let [x, y, z, w] = operand.swizzle.map(|component| value[component as usize]);
    if operand.negate {
        [-x, -y, -z, -w]
    } else {
        [x, y, z, w]
    }
}

fn arithmetic(unit: &ShaderUnit, state: &mut ShaderState, op: &Op) {
    let src1 = operand(unit, state, &op.sources[0]);
    let src2 = operand(unit, state, &op.sources[1]);
    let instruction = op.instruction;

    let result: Vec4 = match op.opcode {
        OpCode::Add => component_wise(src1, src2, |a, b| a + b),
        OpCode::Mul => component_wise(src1, src2, multiply),
        OpCode::Max => component_wise(src1, src2, |a, b| if a > b { a } else { b }),
        OpCode::Min => component_wise(src1, src2, |a, b| if a < b { a } else { b }),
        OpCode::Dp3 => [dot(&src1[..3], &src2[..3]); 4],
        OpCode::Dp4 => [dot(&src1, &src2); 4],
        OpCode::Dph | OpCode::DphI => [dot(&src1[..3], &src2[..3]) + src2[3]; 4],
        OpCode::Mov => src1,
        OpCode::Flr => [
            src1[0].floor(),
            src1[1].floor(),
            src1[2].floor(),
            src1[3].floor(),
        ],
        OpCode::Rcp => [1.0 / src1[0]; 4],
        OpCode::Rsq => [1.0 / src1[0].sqrt(); 4],
        OpCode::Ex2 => [src1[0].exp2(); 4],
        OpCode::Lg2 => [src1[0].log2(); 4],
        OpCode::Sge | OpCode::SgeI => {
            component_wise(src1, src2, |a, b| (a >= b) as u32 as f32)
        }
        OpCode::Slt | OpCode::SltI => {
            component_wise(src1, src2, |a, b| (a < b) as u32 as f32)
        }
        OpCode::Dst | OpCode::DstI => {
            [1.0, multiply(src1[1], src2[1]), src1[2], src2[3]]
        }
        OpCode::LitP => {
            state.condition = [src1[0] >= 0.0, src1[3] >= 0.0];
            [
                src1[0].max(0.0),
                src1[1].clamp(-127.9961, 127.9961),
                0.0,
                src1[3].max(0.0),
            ]
        }
        OpCode::Mova => {
            let mask = op.mask;
            if mask & 0b1000 != 0 {
                state.address[0] = src1[0] as i32;
            }
            if mask & 0b0100 != 0 {
                state.address[1] = src1[1] as i32;
            }
            return;
        }
        OpCode::Cmp => {
            let modes = instruction.compare_modes();
            state.condition[0] = compare(modes[0], src1[0], src2[0]);
            state.condition[1] = compare(modes[1], src1[1], src2[1]);
            return;
        }
        other => {
            log::debug!("unimplemented shader opcode {other:?}");
            return;
        }
    };

    write_masked(state, op.destination, op.mask, result);
}

fn multiply_add(unit: &ShaderUnit, state: &mut ShaderState, op: &Op) {
    let src1 = operand(unit, state, &op.sources[0]);
    let src2 = operand(unit, state, &op.sources[1]);
    let src3 = operand(unit, state, &op.sources[2]);

    let result = [
        multiply(src1[0], src2[0]) + src3[0],
        multiply(src1[1], src2[1]) + src3[1],
        multiply(src1[2], src2[2]) + src3[2],
        multiply(src1[3], src2[3]) + src3[3],
    ];
    write_masked(state, op.destination, op.mask, result);
}

#[inline(always)]
fn multiply(a: f32, b: f32) -> f32 {
    let product = a * b;
    if product.is_nan() & !a.is_nan() & !b.is_nan() {
        0.0
    } else {
        product
    }
}

#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(&x, &y)| multiply(x, y)).sum()
}

#[inline]
fn component_wise(a: Vec4, b: Vec4, f: impl Fn(f32, f32) -> f32) -> Vec4 {
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])]
}

fn write_masked(state: &mut ShaderState, register: u32, mask: u32, value: Vec4) {
    let slot = match register {
        0x00..=0x0F => &mut state.output[register as usize],
        0x10..=0x1F => &mut state.temp[(register - 0x10) as usize],
        _ => return,
    };
    for component in 0..4 {
        if mask & (0b1000 >> component) != 0 {
            slot[component] = value[component];
        }
    }
}

#[inline(always)]
fn compare(mode: u32, a: f32, b: f32) -> bool {
    match mode {
        0 => a == b,
        1 => a != b,
        2 => a < b,
        3 => a <= b,
        4 => a > b,
        5 => a >= b,
        _ => true,
    }
}

fn flow_condition(unit: &ShaderUnit, state: &ShaderState, instruction: Instruction) -> bool {
    match instruction.opcode() {
        OpCode::Call => true,
        OpCode::CallU | OpCode::IfU => unit.bool_uniforms & (1 << instruction.bool_index()) != 0,
        OpCode::JmpU => {
            let set = unit.bool_uniforms & (1 << instruction.bool_index()) != 0;
            set == (instruction.flow_target().1 & 1 == 0)
        }
        _ => {
            let reference = instruction.condition_reference();
            let x = state.condition[0] == reference[0];
            let y = state.condition[1] == reference[1];
            match instruction.condition_op() {
                0 => x || y,
                1 => x && y,
                2 => x,
                _ => y,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_with(program: &[u32], descriptors: &[u32]) -> ShaderUnit {
        let mut unit = ShaderUnit::new();
        for (i, &word) in program.iter().enumerate() {
            unit.program[i] = word;
        }
        for (i, &word) in descriptors.iter().enumerate() {
            unit.descriptors[i] = word;
        }
        unit
    }

    const IDENTITY: u32 = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);

    #[test]
    fn fingerprints_hashed_again_by_runs_are_whole_ones() {
        let mut unit = ShaderUnit::new();
        let mut seed = 3u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut seen = std::collections::HashSet::new();
        for round in 0..60 {
            match round % 4 {
                0 => {
                    unit.program_write_offset = random() as usize % PROGRAM_SIZE;
                    for _ in 0..random() % 300 {
                        unit.upload_program(random());
                    }
                }
                1 => {
                    unit.descriptor_write_offset = random() as usize % DESCRIPTOR_SIZE;
                    for _ in 0..1 + random() % 20 {
                        unit.upload_descriptor(random());
                    }
                }
                2 => unit.program[random() as usize % PROGRAM_SIZE] ^= 1 << (random() % 32),
                _ => {
                    unit.program_write_offset = 0;
                    for i in 0..64 {
                        let word = unit.program[i];
                        unit.upload_program(word);
                    }
                }
            }
            unit.decoded = None;
            let whole = unit.fingerprint();
            unit.prepare();
            assert_eq!(unit.fingerprint(), whole, "round {round}");
            seen.insert(whole);
        }
        assert_eq!(seen.len(), 45);
    }

    struct Random(u64, bool);

    impl Random {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        fn below(&mut self, n: u32) -> u32 {
            self.next() % n
        }

        fn float(&mut self) -> f32 {
            match self.below(40) {
                _ if self.1 => (self.next() as f32 / u32::MAX as f32 - 0.5) * 4.0,
                0 => 0.0,
                1 => -0.0,
                2 => f32::INFINITY,
                3 => f32::NEG_INFINITY,
                4 => f32::NAN,
                _ => (self.next() as f32 / u32::MAX as f32 - 0.5) * 16.0,
            }
        }
    }

    fn one_by_one(unit: &ShaderUnit, inputs: &[[Vec4; INPUT_REGISTERS]]) -> Vec<[Vec4; OUTPUT_REGISTERS]> {
        inputs
            .iter()
            .map(|&input| {
                let mut state = ShaderState::new();
                state.input = input;
                run(unit, &mut state);
                state.output
            })
            .collect()
    }

    fn batched(unit: &ShaderUnit, inputs: &[[Vec4; INPUT_REGISTERS]]) -> Vec<[Vec4; OUTPUT_REGISTERS]> {
        let program = unit.decoded.as_ref().expect("a prepared unit");
        let mut outputs = vec![[ZERO; OUTPUT_REGISTERS]; inputs.len()];
        let (mut blocks, mut forks) = (Vec::new(), Vec::new());
        let uniforms = batch::Uniforms::new(unit);
        for (inputs, outputs) in inputs.chunks(batch::LANES).zip(outputs.chunks_mut(batch::LANES)) {
            batch::run(unit, &uniforms, program, inputs, outputs, &mut blocks, &mut forks);
        }
        outputs
    }

    #[test]
    fn a_batch_without_divergence_needs_no_output_copy() {
        let mut unit = unit_with(&[0x13 << 26, 0x22 << 26], &[IDENTITY]);
        unit.prepare();
        let program = unit.decoded.as_ref().expect("prepared");
        let uniforms = batch::Uniforms::new(&unit);
        let (mut blocks, mut forks) = (Vec::new(), Vec::new());
        let mut random = Random(1, false);
        for count in 1..=batch::LANES {
            let inputs: Vec<[Vec4; INPUT_REGISTERS]> = (0..count)
                .map(|_| std::array::from_fn(|_| std::array::from_fn(|_| random.float())))
                .collect();
            let mut outputs = vec![[ZERO; OUTPUT_REGISTERS]; count];
            batch::run(&unit, &uniforms, program, &inputs, &mut outputs, &mut blocks, &mut forks);
            assert!(same(&outputs, &one_by_one(&unit, &inputs)));
            assert_eq!(forks.capacity(), 0);
        }
    }

    #[cfg_attr(not(feature = "jit"), allow(unused_variables))]
    fn assert_compiled(unit: &ShaderUnit, inputs: &[[Vec4; INPUT_REGISTERS]], single: &[[Vec4; OUTPUT_REGISTERS]]) {
        #[cfg(feature = "jit")]
        for tier in [jit::Tier::Quick, jit::Tier::Full, jit::Tier::Careful] {
            let program = unit.decoded.as_ref().expect("a prepared unit");
            let compiled = jit::compile(program, unit.entry_point, tier).unwrap_or_else(|error| panic!("the program did not compile, {error}"));
            assert!(same(&run_compiled(&compiled, unit, inputs), single), "compiled {tier:?}");
        }
    }

    #[cfg(feature = "jit")]
    fn run_compiled(compiled: &jit::Compiled, unit: &ShaderUnit, inputs: &[[Vec4; INPUT_REGISTERS]]) -> Vec<[Vec4; OUTPUT_REGISTERS]> {
        let program = unit.decoded.as_ref().expect("a prepared unit");
        let mut outputs = vec![[ZERO; OUTPUT_REGISTERS]; inputs.len()];
        let uniforms = batch::Uniforms::new(unit);
        let (mut blocks, mut forks) = (Vec::new(), Vec::new());
        jit::run_quads(
            compiled,
            unit,
            program,
            &[ZERO; INPUT_REGISTERS],
            inputs.len(),
            |first, read, rows| to_rows(read, &inputs[first..], rows),
            |first, written, rows| from_rows(written, rows, &mut outputs[first..]),
            |inputs, outputs| run_rows(unit, &uniforms, program, inputs, outputs, &mut blocks, &mut forks),
        );
        outputs
    }

    fn run_vertices(unit: &ShaderUnit, inputs: &[[Vec4; INPUT_REGISTERS]]) -> Vec<[Vec4; OUTPUT_REGISTERS]> {
        #[cfg(feature = "jit")]
        if unit.decoded.as_ref().is_some_and(|program| jit::compile(program, unit.entry_point, jit::Tier::Full).is_ok()) {
            assert_compiled(unit, inputs, &one_by_one(unit, inputs));
        }
        super::run_vertices(unit, inputs)
    }

    fn same(a: &[[Vec4; OUTPUT_REGISTERS]], b: &[[Vec4; OUTPUT_REGISTERS]]) -> bool {
        let same = |x: f32, y: f32| (x.is_nan() && y.is_nan()) || x.to_bits() == y.to_bits();
        a.len() == b.len() && a.iter().flatten().flatten().zip(b.iter().flatten().flatten()).all(|(&x, &y)| same(x, y))
    }

    #[test]
    fn the_uniforms_feeding_an_output_are_followed_through_the_program() {
        let arithmetic = |op: u32, destination: u32, index: u32, wide: u32, narrow: u32| {
            (op << 26) | (destination << 21) | (index << 19) | (wide << 12) | (narrow << 7)
        };
        let (add, dp4, mul, mov, end) = (0x00, 0x02, 0x08, 0x13, 0x22 << 26);
        let program = [
            arithmetic(dp4, 0x00, 0, 0x20, 0x00),
            arithmetic(mul, 0x10, 0, 0x25, 0x01),
            arithmetic(add, 0x01, 0, 0x26, 0x10),
            arithmetic(mov, 0x02, 0, 0x29, 0x00),
            end,
            arithmetic(mov, 0x00, 0, 0x2A, 0x00),
        ];
        let mut unit = unit_with(&program, &[IDENTITY]);
        unit.prepare();
        assert_eq!(unit.uniforms_feeding(0b001, 0), (1 << 0, 0));
        assert_eq!(unit.uniforms_feeding(0b011, 0), (1 << 0 | 1 << 5 | 1 << 6, 0));
        assert_eq!(unit.uniforms_feeding(0b100, 0), (1 << 9, 0));
        let indexed = [
            arithmetic(dp4, 0x00, 1, 0x20 + 20, 0x00),
            arithmetic(dp4, 0x01, 1, 0x20 + 20, 0x01),
            arithmetic(add, 0x02, 0, 0x20 + 94, 0x01),
            end,
        ];
        let mut unit = unit_with(&indexed, &[IDENTITY]);
        unit.prepare();
        let palette = ((1 << 96) - 1) & !((1 << 20) - 1);
        assert_eq!(unit.uniforms_feeding(0b001, 0b100), (palette & !(1 << 94), 0), "the sprite's offset is not the palette's");
        let sprites = [arithmetic(dp4, 0x00, 1, 0x20 + 20, 0x00), arithmetic(mov, 0x02, 1, 0x20 + 30, 0x00), end];
        let mut unit = unit_with(&sprites, &[IDENTITY]);
        unit.prepare();
        let own = ((1 << 30) - 1) & !((1 << 20) - 1);
        assert_eq!(unit.uniforms_feeding(0b001, 0b100), (own, ((1 << 96) - 1) & !((1 << 30) - 1)));
    }

    #[test]
    fn batches_shade_like_the_interpreter() {
        let mut random = Random(1, false);
        let arithmetic = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x12, 0x13];
        let inverted = [0x18, 0x19, 0x1A, 0x1B];
        for round in 0..300 {
            random.1 = round % 2 == 1;
            let mut unit = ShaderUnit::new();
            for uniform in unit.float_uniforms.iter_mut() {
                *uniform = std::array::from_fn(|_| random.float());
            }
            for descriptor in unit.descriptors.iter_mut() {
                *descriptor = (random.next() & 0x7FFF_FFF0) | (random.below(15) + 1);
            }
            let mut program = Vec::new();
            program.push((0x12 << 26) | (random.below(16) << 12) | random.below(32));
            for _ in 0..24 {
                let (destination, index, descriptor) = (random.below(32), random.below(4), random.below(32));
                let wide = random.below(0x80);
                let narrow = random.below(0x20);
                let word = match random.below(10) {
                    0..=5 => {
                        let op = arithmetic[random.below(arithmetic.len() as u32) as usize];
                        (op << 26) | (destination << 21) | (index << 19) | (wide << 12) | (narrow << 7) | descriptor
                    }
                    6 => {
                        let op = inverted[random.below(inverted.len() as u32) as usize];
                        (op << 26) | (destination << 21) | (index << 19) | (narrow << 14) | (wide << 7) | descriptor
                    }
                    7 => {
                        let modes = (random.below(8) << 24) | (random.below(8) << 21);
                        (0x2E << 26) | modes | (index << 19) | (wide << 12) | (narrow << 7) | descriptor
                    }
                    8 => {
                        let (src1, src3) = (random.below(0x20), random.below(0x20));
                        (0b111 << 29) | (destination << 24) | (index << 22) | (src1 << 17) | (wide << 10) | (src3 << 5) | descriptor
                    }
                    _ => {
                        let (src1, src2) = (random.below(0x20), random.below(0x20));
                        (0b110 << 29) | (destination << 24) | (index << 22) | (src1 << 17) | (src2 << 12) | (wide << 5) | descriptor
                    }
                };
                program.push(word);
            }
            program.push(0x22 << 26);
            for (i, &word) in program.iter().enumerate() {
                unit.program[i] = word;
            }
            unit.prepare();
            let count = 1 + random.below(20) as usize;
            let inputs: Vec<[Vec4; INPUT_REGISTERS]> = (0..count)
                .map(|_| std::array::from_fn(|_| std::array::from_fn(|_| random.float())))
                .collect();
            let single = one_by_one(&unit, &inputs);
            assert!(same(&run_vertices(&unit, &inputs), &single), "program {program:08X?}");
            assert!(same(&batched(&unit, &inputs), &single), "program {program:08X?} batched");
        }
    }

    #[test]
    fn batches_that_branch_apart_shade_like_the_interpreter() {
        let mut random = Random(3, false);
        let arithmetic = [0x00, 0x01, 0x02, 0x03, 0x08, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x13];
        for round in 0..300 {
            random.1 = round % 2 == 1;
            let mut unit = ShaderUnit::new();
            for uniform in unit.float_uniforms.iter_mut() {
                *uniform = std::array::from_fn(|_| random.float());
            }
            for descriptor in unit.descriptors.iter_mut() {
                *descriptor = (random.next() & 0x7FFF_FFF0) | (random.below(15) + 1);
            }
            unit.int_uniforms[0] = [2 + random.below(3) as u8, 0, 1, 0];
            let arith = |random: &mut Random| {
                let op = arithmetic[random.below(arithmetic.len() as u32) as usize];
                let (destination, wide, narrow) = (random.below(32), random.below(0x80), random.below(0x20));
                (op << 26) | (destination << 21) | (wide << 12) | (narrow << 7) | random.below(32)
            };
            let cmp = |random: &mut Random| {
                let modes = (random.below(6) << 24) | (random.below(6) << 21);
                (0x2E << 26) | modes | (random.below(0x80) << 12) | (random.below(0x20) << 7)
            };
            let test = |random: &mut Random| (random.below(4) << 24) | (random.below(4) << 22);
            let mut program: Vec<u32> = Vec::new();
            for _ in 0..6 {
                match random.below(5) {
                    0 | 1 => (0..3).for_each(|_| program.push(arith(&mut random))),
                    2 => {
                        program.push(cmp(&mut random));
                        let at = program.len();
                        program.push(0);
                        (0..1 + random.below(3)).for_each(|_| program.push(arith(&mut random)));
                        let otherwise = program.len() as u32;
                        let count = random.below(3);
                        (0..count).for_each(|_| program.push(arith(&mut random)));
                        program[at] = (0x28 << 26) | test(&mut random) | (otherwise << 10) | count;
                    }
                    3 => {
                        program.push(cmp(&mut random));
                        let at = program.len();
                        program.push(0);
                        (0..1 + random.below(3)).for_each(|_| program.push(arith(&mut random)));
                        program[at] = (0x2C << 26) | test(&mut random) | ((program.len() as u32) << 10);
                    }
                    _ => {
                        let at = program.len();
                        program.push(0);
                        program.push(arith(&mut random));
                        program.push(cmp(&mut random));
                        program.push((0x23 << 26) | test(&mut random));
                        program.push(arith(&mut random));
                        program[at] = (0x29 << 26) | (((program.len() - 1) as u32) << 10);
                    }
                }
            }
            program.push(cmp(&mut random));
            let call = program.len();
            program.push(0);
            program.push(arith(&mut random));
            program.push(0x22 << 26);
            let routine = program.len() as u32;
            (0..2).for_each(|_| program.push(arith(&mut random)));
            program[call] = (0x25 << 26) | test(&mut random) | (routine << 10) | 2;
            for (i, &word) in program.iter().enumerate() {
                unit.program[i] = word;
            }
            unit.prepare();
            let count = 1 + random.below(24) as usize;
            let inputs: Vec<[Vec4; INPUT_REGISTERS]> = (0..count)
                .map(|_| std::array::from_fn(|_| std::array::from_fn(|_| random.float())))
                .collect();
            let single = one_by_one(&unit, &inputs);
            assert!(same(&run_vertices(&unit, &inputs), &single), "program {program:08X?}");
            assert!(same(&batched(&unit, &inputs), &single), "program {program:08X?} batched");
        }
    }

    #[test]
    fn parted_branches_shade_like_the_interpreter() {
        fn block(random: &mut Random, program: &mut Vec<u32>, depth: u32) {
            let arithmetic = [0x00, 0x01, 0x02, 0x03, 0x08, 0x0B, 0x0C, 0x0D, 0x0E, 0x12, 0x13];
            for _ in 0..1 + random.below(3) {
                let choices = match depth {
                    0 => 8,
                    1 | 2 => 7,
                    _ => 3,
                };
                match random.below(choices) {
                    7 => {
                        let at = program.len();
                        program.push(0);
                        block(random, program, depth + 1);
                        program[at] = (0x29 << 26) | (((program.len() - 1) as u32) << 10);
                    }
                    5 | 6 => {
                        let at = program.len();
                        program.push(0);
                        block(random, program, depth + 1);
                        let lands = match random.below(2) {
                            0 => program.len() as u32,
                            _ => {
                                let jump = program.len();
                                program.push(0);
                                let otherwise = program.len() as u32;
                                block(random, program, depth + 1);
                                program[jump] = (0x2D << 26) | (random.below(16) << 22) | ((program.len() as u32) << 10) | random.below(2);
                                otherwise
                            }
                        };
                        program[at] = (0x2C << 26) | (random.below(4) << 24) | (random.below(4) << 22) | (lands << 10);
                    }
                    0 | 1 => {
                        let op = arithmetic[random.below(arithmetic.len() as u32) as usize];
                        let (destination, wide, narrow) = (random.below(32), random.below(0x80), random.below(0x20));
                        program.push((op << 26) | (destination << 21) | (random.below(4) << 19) | (wide << 12) | (narrow << 7) | random.below(32));
                    }
                    2 => {
                        let modes = (random.below(6) << 24) | (random.below(6) << 21);
                        program.push((0x2E << 26) | modes | (random.below(0x80) << 12) | (random.below(0x20) << 7));
                    }
                    _ => {
                        let at = program.len();
                        program.push(0);
                        block(random, program, depth + 1);
                        let otherwise = program.len() as u32;
                        if random.below(3) != 0 {
                            block(random, program, depth + 1);
                        }
                        let count = program.len() as u32 - otherwise;
                        program[at] = match random.below(4) {
                            0 => (0x27 << 26) | (random.below(16) << 22),
                            _ => (0x28 << 26) | (random.below(4) << 24) | (random.below(4) << 22),
                        } | (otherwise << 10)
                            | count;
                    }
                }
            }
        }
        let mut random = Random(5, false);
        for round in 0..300 {
            random.1 = round % 2 == 1;
            let mut unit = ShaderUnit::new();
            for uniform in unit.float_uniforms.iter_mut() {
                *uniform = std::array::from_fn(|_| random.float());
            }
            for descriptor in unit.descriptors.iter_mut() {
                *descriptor = (random.next() & 0x7FFF_FFF0) | (random.below(15) + 1);
            }
            unit.bool_uniforms = random.next() as u16;
            unit.int_uniforms[0] = [random.below(3) as u8, 0, 1, 0];
            let mut program = vec![(0x12 << 26) | (random.below(16) << 12) | random.below(32)];
            block(&mut random, &mut program, 0);
            let call = program.len();
            program.push(0);
            block(&mut random, &mut program, 2);
            program.push(0x22 << 26);
            let routine = program.len() as u32;
            block(&mut random, &mut program, 1);
            let count = program.len() as u32 - routine;
            program[call] = (0x25 << 26) | (random.below(4) << 24) | (random.below(4) << 22) | (routine << 10) | count;
            for (i, &word) in program.iter().enumerate() {
                unit.program[i] = word;
            }
            unit.prepare();
            let count = 1 + random.below(24) as usize;
            let inputs: Vec<[Vec4; INPUT_REGISTERS]> = (0..count)
                .map(|_| std::array::from_fn(|_| std::array::from_fn(|_| random.float())))
                .collect();
            assert!(same(&run_vertices(&unit, &inputs), &one_by_one(&unit, &inputs)), "program {program:08X?}");
            #[cfg(feature = "jit")]
            {
                let compiled = jit::compiled(&unit, unit.decoded.as_ref().expect("prepared")).expect("compiled");
                assert_eq!(compiled.parted(), 0, "program {program:08X?} gave batches back where they parted");
            }
        }
    }

    #[test]
    #[ignore]
    fn batch_speed() {
        let mut random = Random(7, false);
        let mut unit = ShaderUnit::new();
        for uniform in unit.float_uniforms.iter_mut() {
            *uniform = std::array::from_fn(|_| (random.next() % 100) as f32 / 50.0 - 1.0);
        }
        unit.descriptors[0] = IDENTITY;
        let dp4 = |dest: u32, uniform: u32, src: u32| (0x02 << 26) | (dest << 21) | (uniform << 12) | (src << 7);
        let mut program = Vec::new();
        for _ in 0..8 {
            for i in 0..4 {
                program.push(dp4(0x10, 0x20 + i, 0));
            }
            for i in 0..4 {
                program.push(dp4(0x00, 0x24 + i, 0x10));
            }
            program.push((0b111 << 29) | (0x11 << 24) | (1 << 17) | (0x28 << 10) | (0x10 << 5));
            program.push((0x0C << 26) | (0x12 << 21) | (0x11 << 12) | (1 << 7));
            program.push((0x08 << 26) | (0x01 << 21) | (0x29 << 12) | (0x12 << 7));
            program.push((0x13 << 26) | (0x02 << 21) | (2 << 12));
        }
        program.push(0x22 << 26);
        for (i, &word) in program.iter().enumerate() {
            unit.program[i] = word;
        }
        unit.prepare();
        let inputs: Vec<[Vec4; INPUT_REGISTERS]> =
            (0..4096).map(|_| std::array::from_fn(|_| std::array::from_fn(|_| (random.next() % 100) as f32 / 50.0))).collect();
        const TIMES: usize = 50;
        let instructions = (program.len() - 1) as f64 * inputs.len() as f64 * TIMES as f64;
        let timed = |shade: &dyn Fn() -> Vec<[Vec4; OUTPUT_REGISTERS]>| {
            let start = std::time::Instant::now();
            for _ in 1..TIMES {
                std::hint::black_box(shade());
            }
            let outputs = shade();
            (outputs, start.elapsed().as_secs_f64())
        };
        super::run_vertices(&unit, &inputs[..8]);
        let (fast, compiled_time) = timed(&|| super::run_vertices(&unit, &inputs));
        let (wide, batched_time) = timed(&|| batched(&unit, &inputs));
        let (single, alone) = timed(&|| one_by_one(&unit, &inputs));
        assert!(same(&wide, &single) && same(&fast, &single));
        println!(
            "compiled {:.2} ns an instruction a vertex, batched {:.2}, one by one {:.2}",
            compiled_time * 1e9 / instructions,
            batched_time * 1e9 / instructions,
            alone * 1e9 / instructions
        );
    }

    #[test]
    #[ignore]
    fn compiled_speed() {
        let mut random = Random(7, false);
        let mut unit = ShaderUnit::new();
        for uniform in unit.float_uniforms.iter_mut() {
            *uniform = std::array::from_fn(|_| (random.next() % 100) as f32 / 50.0 - 1.0);
        }
        unit.descriptors[0] = IDENTITY;
        let dp4 = |dest: u32, uniform: u32, src: u32| (0x02 << 26) | (dest << 21) | (uniform << 12) | (src << 7);
        let mut program = Vec::new();
        for _ in 0..8 {
            for i in 0..4 {
                program.push(dp4(0x10, 0x20 + i, 0));
            }
            for i in 0..4 {
                program.push(dp4(0x00, 0x24 + i, 0x10));
            }
            program.push((0b111 << 29) | (0x11 << 24) | (1 << 17) | (0x28 << 10) | (0x10 << 5));
            program.push((0x0C << 26) | (0x12 << 21) | (0x11 << 12) | (1 << 7));
            program.push((0x08 << 26) | (0x01 << 21) | (0x29 << 12) | (0x12 << 7));
            program.push((0x13 << 26) | (0x02 << 21) | (2 << 12));
        }
        program.push(0x22 << 26);
        for (i, &word) in program.iter().enumerate() {
            unit.program[i] = word;
        }
        unit.prepare();
        let inputs: Vec<[Vec4; INPUT_REGISTERS]> =
            (0..4096).map(|_| std::array::from_fn(|_| std::array::from_fn(|_| (random.next() % 100) as f32 / 50.0))).collect();
        super::run_vertices(&unit, &inputs[..8]);
        let start = std::time::Instant::now();
        for _ in 0..400 {
            std::hint::black_box(super::run_vertices(&unit, &inputs));
        }
        let instructions = (program.len() - 1) as f64 * inputs.len() as f64 * 400.0;
        println!("compiled {:.3} ns an instruction a vertex", start.elapsed().as_secs_f64() * 1e9 / instructions);
    }

    const FIRST_LEFTOVER: u32 = 41;

    fn random_word(random: &mut Random, at: u32) -> u32 {
        const ARITHMETIC: [u32; 11] = [0x00, 0x01, 0x02, 0x08, 0x0C, 0x0D, 0x13, 0x0B, 0x12, 0x2E, 0x38];
        const FLOW: [u32; 11] = [0x20, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2C, 0x2D];
        if random.below(4) != 0 {
            return ARITHMETIC[random.below(11) as usize] << 26 | random.below(1 << 26);
        }
        let destination = if random.below(8) == 0 { random.below(48) } else { at + 1 + random.below(6) };
        FLOW[random.below(11) as usize] << 26 | random.below(16) << 22 | destination << 10 | random.below(5)
    }

    fn random_unit(random: &mut Random) -> ShaderUnit {
        let program: Vec<u32> = (0..FIRST_LEFTOVER - 1).map(|at| random_word(random, at)).chain([0x22 << 26]).collect();
        let descriptors: Vec<u32> = (0..DESCRIPTOR_SIZE).map(|_| random.next()).collect();
        let mut unit = unit_with(&program, &descriptors);
        unit.entry_point = random.below(8);
        for uniform in unit.float_uniforms.iter_mut() {
            *uniform = std::array::from_fn(|_| random.float());
        }
        unit.bool_uniforms = random.next() as u16;
        unit.int_uniforms = std::array::from_fn(|_| [random.below(3) as u8, random.below(4) as u8, random.below(3) as u8, 0]);
        unit
    }

    fn change_a_word(random: &mut Random, unit: &mut ShaderUnit) {
        match random.below(8) {
            0 => unit.descriptors[random.below(DESCRIPTOR_SIZE as u32) as usize] ^= 1 << random.below(32),
            1 => unit.program[random.below(FIRST_LEFTOVER) as usize] ^= 1 << random.below(32),
            _ => {
                let at = FIRST_LEFTOVER + random.below(60);
                unit.program[at as usize] = random_word(random, at);
            }
        }
    }

    #[test]
    fn programs_with_the_same_code_key_shade_the_same() {
        let mut random = Random(7, false);
        let (mut equal, mut differing, mut run_as_code) = (0, 0, 0);
        for round in 0..3000 {
            let mut first = random_unit(&mut random);
            let mut second = first.clone();
            for _ in 0..1 + random.below(6) {
                change_a_word(&mut random, &mut second);
            }
            first.prepare();
            second.prepare();
            let entry = first.entry_point;
            let key = |unit: &ShaderUnit| unit.decoded.as_ref().expect("prepared").code_key(entry);
            let (Some(first_key), Some(second_key)) = (key(&first), key(&second)) else { continue };
            if first_key != second_key {
                differing += 1;
                continue;
            }
            equal += 1;
            let inputs: Vec<[Vec4; INPUT_REGISTERS]> =
                (0..9).map(|_| std::array::from_fn(|_| std::array::from_fn(|_| random.float()))).collect();
            let expected = one_by_one(&second, &inputs);
            assert!(same(&one_by_one(&first, &inputs), &expected), "round {round} one by one");
            assert!(same(&batched(&first, &inputs), &expected), "round {round} in batches");
            #[cfg(feature = "jit")]
            for tier in [jit::Tier::Quick, jit::Tier::Full, jit::Tier::Careful] {
                let Ok(compiled) = jit::compile(first.decoded.as_ref().expect("prepared"), entry, tier) else { continue };
                assert!(same(&run_compiled(&compiled, &second, &inputs), &expected), "round {round} compiled {tier:?}");
                run_as_code += 1;
            }
        }
        println!("{equal} equal keys, {differing} differing, {run_as_code} compiled runs");
        assert!(equal > 300 && differing > 100, "{equal} equal, {differing} differing");
        assert!(run_as_code > 900 || cfg!(not(feature = "jit")), "{run_as_code} compiled runs");
    }

    #[cfg(feature = "jit")]
    #[test]
    fn a_geometry_program_shares_its_code_with_one_that_has_leftovers() {
        let set_emit = |slot: u32, completes: u32| 0x2B << 26 | slot << 24 | completes << 23;
        const MOV: u32 = 0x13 << 26;
        const EMIT: u32 = 0x2A << 26;
        const END: u32 = 0x22 << 26;
        let clean = [set_emit(0, 0), MOV, EMIT, set_emit(1, 0), 1 << 7, EMIT, set_emit(2, 1), MOV, EMIT, END];
        let leftover = MOV | 5 << 21 | 3 << 12;
        let mut first = unit_with(&clean, &[IDENTITY]);
        let mut second = unit_with(&[&clean[..], &[leftover]].concat(), &[IDENTITY, 9]);
        first.prepare();
        second.prepare();
        let (from, program) = (first.decoded.as_ref().expect("prepared"), second.decoded.as_ref().expect("prepared"));
        assert_eq!(from.code_key(0), program.code_key(0));
        assert_ne!((from.inputs, from.outputs), (program.inputs, program.outputs));
        let inputs = typical_inputs(7);
        let expected: Vec<Vec<batch::Triangle>> = inputs
            .iter()
            .map(|input| {
                let mut state = ShaderState::new();
                state.input = *input;
                let mut emitter = Emitter::default();
                run_geometry(&second, &mut state, &mut emitter);
                emitter.triangles
            })
            .collect();
        for tier in [jit::Tier::Quick, jit::Tier::Full, jit::Tier::Careful] {
            let compiled = jit::compile(from, 0, tier).expect("compiled");
            let mut triangles = Vec::new();
            jit::run_geometry(&compiled, &second, program, &inputs, &mut triangles, |_, _| panic!("given back"));
            assert_eq!(triangles, expected, "{tier:?}");
        }
    }

    #[test]
    fn a_code_key_covers_what_can_run() {
        let key = |words: &[u32], descriptors: &[u32], entry| Program::decode(&unit_with(words, descriptors)).code_key(entry);
        const MOV: u32 = 0x13 << 26 | 0x10 << 21;
        const END: u32 = 0x22 << 26;
        let call = |to: u32, count: u32| 0x24 << 26 | to << 10 | count;
        let program = [call(3, 1), END, 0, MOV, 0];
        let whole = key(&program, &[IDENTITY], 0);
        assert!(whole.is_some());
        assert_eq!(key(&[call(3, 1), END, MOV, MOV, MOV], &[IDENTITY, 7], 0), whole);
        assert_ne!(key(&[call(3, 1), END, 0, MOV | 1 << 12, 0], &[IDENTITY], 0), whole);
        assert_ne!(key(&program, &[IDENTITY ^ 1], 0), whole);
        assert_ne!(key(&program, &[IDENTITY], 3), whole);
        assert_eq!(key(&[call(3, 1), END, 0, 0x2C << 26 | 9 << 10, END], &[], 0), None);
        assert_eq!(key(&[0x20 << 26, END], &[], 0), None);
    }

    #[cfg(feature = "jit")]
    #[test]
    #[ignore]
    fn compile_ahead_speed() {
        const PROGRAMS: u32 = 100;
        let programs: Vec<Program> = (0..PROGRAMS)
            .map(|n| {
                let mut unit = typical_unit(n % 2 == 1);
                unit.program[0] ^= (n / 2) << 7;
                Program::decode(&unit)
            })
            .collect();
        for workers in [1, 2] {
            let started = std::time::Instant::now();
            std::thread::scope(|scope| {
                for worker in 0..workers {
                    let share = programs.iter().skip(worker).step_by(workers);
                    scope.spawn(move || share.for_each(|program| drop(std::hint::black_box(jit::compile(program, 0, jit::Tier::Full)))));
                }
            });
            println!("{PROGRAMS} programs ahead on {workers} threads: {:?}", started.elapsed());
        }
        let started = std::time::Instant::now();
        for program in &programs {
            std::hint::black_box(program.reached_in_whole_blocks(0).map(|reached| program.hash_of(&reached)));
        }
        println!("a new code key: {:?}", started.elapsed() / PROGRAMS);
        let started = std::time::Instant::now();
        for _ in 0..100_000 {
            std::hint::black_box(programs[0].code_key(std::hint::black_box(0)));
        }
        println!("a known code key: {:?}", started.elapsed() / 100_000);
    }

    #[cfg(feature = "jit")]
    fn typical_unit(skinned: bool) -> ShaderUnit {
        const XYZW: u32 = 0x1B;
        const XXXX: u32 = 0x00;
        const YYYY: u32 = 0x55;
        const ZZZZ: u32 = 0xAA;
        const X: u32 = 8;
        const Y: u32 = 4;
        const Z: u32 = 2;
        const W: u32 = 1;
        const XYZ: u32 = 14;
        const FULL: u32 = 15;
        #[derive(Default)]
        struct Writer {
            words: Vec<u32>,
            descriptors: Vec<u32>,
        }
        impl Writer {
            fn descriptor(&mut self, mask: u32, swizzles: [u32; 3]) -> u32 {
                let word = mask | swizzles[0] << 5 | swizzles[1] << 14 | swizzles[2] << 23;
                let at = self.descriptors.iter().position(|&kept| kept == word).unwrap_or_else(|| {
                    self.descriptors.push(word);
                    self.descriptors.len() - 1
                });
                at as u32
            }
            fn two(&mut self, op: u32, destination: u32, mask: u32, (first, a, index): (u32, u32, u32), (second, b): (u32, u32)) {
                let descriptor = self.descriptor(mask, [a, b, XYZW]);
                self.words.push(op << 26 | destination << 21 | index << 19 | first << 12 | second << 7 | descriptor);
            }
            fn mad(&mut self, destination: u32, mask: u32, (first, a): (u32, u32), (second, b): (u32, u32), third: u32) {
                let descriptor = self.descriptor(mask, [a, b, XYZW]);
                assert!(descriptor < 32);
                self.words.push(0b111 << 29 | destination << 24 | first << 17 | second << 10 | third << 5 | descriptor);
            }
        }
        const ADD: u32 = 0;
        const DP3: u32 = 1;
        const DP4: u32 = 2;
        const MUL: u32 = 8;
        const MAX: u32 = 12;
        const RCP: u32 = 14;
        const RSQ: u32 = 15;
        const MOVA: u32 = 18;
        const MOV: u32 = 19;
        let temp = |register: u32| 0x10 + register;
        let uniform = |register: u32| 0x20 + register;
        let mut code = Writer::default();
        code.two(MOV, temp(0), XYZ, (0, XYZW, 0), (0, XYZW));
        code.two(MOV, temp(0), W, (uniform(93), XXXX, 0), (0, XYZW));
        if skinned {
            code.two(MUL, temp(1), FULL, (uniform(93), YYYY, 0), (5, XYZW));
            code.two(MOVA, 0, X | Y, (temp(1), XYZW, 0), (0, XYZW));
            code.two(MOV, temp(4), FULL, (uniform(94), XYZW, 0), (0, XYZW));
            code.two(MOV, temp(5), FULL, (uniform(94), XYZW, 0), (0, XYZW));
            for (address, weight) in [(1, XXXX), (2, YYYY)] {
                for (row, mask) in [X, Y, Z].into_iter().enumerate() {
                    code.two(DP4, temp(2), mask, (uniform(20 + row as u32), XYZW, address), (temp(0), XYZW));
                }
                for (row, mask) in [X, Y, Z].into_iter().enumerate() {
                    code.two(DP3, temp(3), mask, (uniform(20 + row as u32), XYZW, address), (1, XYZW));
                }
                code.mad(temp(4), XYZ, (6, weight), (temp(2), XYZW), temp(4));
                code.mad(temp(5), XYZ, (6, weight), (temp(3), XYZW), temp(5));
            }
            code.two(MOV, temp(4), W, (uniform(93), XXXX, 0), (0, XYZW));
        } else {
            code.two(MOV, temp(4), FULL, (temp(0), XYZW, 0), (0, XYZW));
            code.two(MOV, temp(5), FULL, (1, XYZW, 0), (0, XYZW));
        }
        for (row, mask) in [X, Y, Z].into_iter().enumerate() {
            code.two(DP4, temp(6), mask, (uniform(4 + row as u32), XYZW, 0), (temp(4), XYZW));
        }
        code.two(MOV, temp(6), W, (uniform(93), XXXX, 0), (0, XYZW));
        for (row, mask) in [X, Y, Z].into_iter().enumerate() {
            code.two(DP3, temp(7), mask, (uniform(4 + row as u32), XYZW, 0), (temp(5), XYZW));
        }
        for (row, mask) in [X, Y, Z, W].into_iter().enumerate() {
            code.two(DP4, 0, mask, (uniform(row as u32), XYZW, 0), (temp(6), XYZW));
        }
        code.two(DP3, temp(8), FULL, (temp(7), XYZW, 0), (temp(7), XYZW));
        code.two(RSQ, temp(8), FULL, (temp(8), XXXX, 0), (0, XYZW));
        code.two(MUL, temp(9), XYZ, (temp(7), XYZW, 0), (temp(8), XYZW));
        code.two(ADD, temp(10), FULL, (uniform(93), XXXX, 0), (temp(9), ZZZZ));
        code.two(MUL, temp(10), FULL, (uniform(93), ZZZZ, 0), (temp(10), XYZW));
        code.two(MAX, temp(10), FULL, (uniform(95), XXXX, 0), (temp(10), XYZW));
        code.two(RSQ, temp(11), FULL, (temp(10), XXXX, 0), (0, XYZW));
        code.two(MUL, temp(12), XYZ, (uniform(93), ZZZZ, 0), (temp(9), XYZW));
        code.two(RCP, temp(13), FULL, (temp(11), XXXX, 0), (0, XYZW));
        code.two(MUL, 1, X | Y, (temp(12), XYZW, 0), (temp(11), XYZW));
        code.two(MOV, 1, Z, (temp(13), XYZW, 0), (0, XYZW));
        code.two(MOV, 1, W, (uniform(94), XYZW, 0), (0, XYZW));
        code.two(MUL, 2, FULL, (uniform(12), XYZW, 0), (2, XYZW));
        code.two(DP4, 3, X, (uniform(8), XYZW, 0), (3, XYZW));
        code.two(DP4, 3, Y, (uniform(9), XYZW, 0), (3, XYZW));
        code.two(MOV, 4, XYZ, (temp(6), XYZW, 0), (0, XYZW));
        code.words.push(0x22 << 26);
        let mut unit = unit_with(&code.words, &code.descriptors);
        let mut random = Random(11, true);
        for uniform in unit.float_uniforms.iter_mut() {
            *uniform = std::array::from_fn(|_| random.float());
        }
        unit.float_uniforms[93] = [1.0, 3.0, 0.5, 0.0];
        unit.float_uniforms[94] = [0.0; 4];
        unit.float_uniforms[95] = [0.01; 4];
        unit.prepare();
        unit
    }

    #[cfg(feature = "jit")]
    fn typical_inputs(count: usize) -> Vec<[Vec4; INPUT_REGISTERS]> {
        let mut random = Random(13, true);
        (0..count)
            .map(|_| {
                let mut input = [ZERO; INPUT_REGISTERS];
                for register in [0, 1, 2, 3, 6] {
                    input[register] = std::array::from_fn(|_| random.float());
                }
                input[5] = std::array::from_fn(|_| random.below(20) as f32);
                input
            })
            .collect()
    }

    #[cfg(feature = "jit")]
    #[test]
    fn typical_programs_shade_like_the_interpreter_without_giving_back() {
        for skinned in [false, true] {
            let unit = typical_unit(skinned);
            let mut inputs = typical_inputs(203);
            for input in inputs.iter_mut().step_by(7) {
                input[1] = ZERO;
            }
            assert!(same(&run_vertices(&unit, &inputs), &one_by_one(&unit, &inputs)));
            assert_eq!(jit::compiled(&unit, unit.decoded.as_ref().expect("prepared")).expect("compiled").returned(), 0);
        }
    }

    #[test]
    fn every_operation_agrees_on_values_at_the_edges() {
        const EDGES: [f32; 24] = [
            0.0, -0.0, 0.5, -0.5, 1.0, -1.0, 1.5, -1.5, 95.0, 96.0, -96.0, -97.0, 127.9961, -127.9961, 128.0, -128.0, 8388609.0, 3e9, -3e9,
            f32::MIN_POSITIVE, f32::MAX, f32::INFINITY, f32::NEG_INFINITY, f32::NAN,
        ];
        let inputs: Vec<[Vec4; INPUT_REGISTERS]> = (0..EDGES.len() * EDGES.len())
            .map(|i| {
                let (x, y) = (EDGES[i % EDGES.len()], EDGES[i / EDGES.len()]);
                let mut input = [ZERO; INPUT_REGISTERS];
                input[0] = [x, y, -x, y];
                input[1] = [y, x, y, 1.0];
                input
            })
            .collect();
        let uniforms = std::array::from_fn(|i| [i as f32, -(i as f32), 1.0 / i as f32, EDGES[i % EDGES.len()]]);
        let operation = |op: u32, destination: u32, first: u32| (op << 26) | (destination << 21) | (first << 12) | (1 << 7);
        let end = 0x22 << 26;
        let mut programs: Vec<Vec<u32>> = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F]
            .into_iter()
            .flat_map(|op| {
                let through = [0x0E, 0x0F].map(|reciprocal| vec![operation(reciprocal, 0x10, 0), operation(op, 0x11, 0x10), operation(0x08, 0, 0x11), end]);
                std::iter::once(vec![operation(op, 0, 0), end]).chain(through)
            })
            .collect();
        for index in [1, 2] {
            for base in [0, 1, 47, 95] {
                programs.push(vec![operation(0x12, 0, 0), operation(0x13, 0, 0x20 + base) | (index << 19), end]);
            }
        }
        for program in programs {
            let mut unit = unit_with(&program, &[IDENTITY]);
            *unit.float_uniforms = uniforms;
            unit.prepare();
            assert!(same(&run_vertices(&unit, &inputs), &one_by_one(&unit, &inputs)), "program {program:08X?}");
        }
    }

    #[cfg(feature = "jit")]
    #[test]
    #[ignore]
    fn typical_speed() {
        for skinned in [false, true] {
            let unit = typical_unit(skinned);
            let program = unit.decoded.as_ref().expect("prepared");
            let inputs = typical_inputs(512);
            let mut quads = vec![[[[0.0; QUAD]; 4]; 16]; inputs.len() / QUAD];
            for (quad, inputs) in quads.iter_mut().zip(inputs.chunks(QUAD)) {
                to_rows(program.inputs, inputs, quad);
            }
            for tier in [jit::Tier::Quick, jit::Tier::Full] {
                let mut compiles: Vec<_> = (0..41)
                    .map(|_| {
                        let start = std::time::Instant::now();
                        std::hint::black_box(jit::compile(program, unit.entry_point, tier).ok());
                        start.elapsed()
                    })
                    .collect();
                compiles.sort();
                let compiled = jit::compile(program, unit.entry_point, tier).expect("compiled");
                for count in [16, 512] {
                    let mut outputs = vec![[[0.0f32; QUAD]; 16]; count / QUAD];
                    let mut times: Vec<_> = (0..201)
                        .map(|_| {
                            let start = std::time::Instant::now();
                            for _ in 0..4096 / count {
                                jit::run_quads(
                                    &compiled,
                                    &unit,
                                    program,
                                    &[ZERO; INPUT_REGISTERS],
                                    count,
                                    |first, read, rows| {
                                        for register in registers(read) {
                                            rows[register] = quads[first / QUAD][register];
                                        }
                                    },
                                    |first, _, rows| outputs[first / QUAD].copy_from_slice(&rows.as_flattened()[..16]),
                                    |_, _| panic!("given back"),
                                );
                            }
                            start.elapsed()
                        })
                        .collect();
                    times.sort();
                    std::hint::black_box(&outputs);
                    println!(
                        "skinned {skinned} {tier:?} draws of {count}: {:.2} ns a vertex, {} bytes, compiled in {:?}",
                        times[20].as_secs_f64() * 1e9 / 4096.0,
                        compiled.bytes(),
                        compiles[8]
                    );
                }
            }
        }
    }

    #[test]
    fn a_branch_that_splits_a_batch() {
        let cmp = (0x2E << 26) | (2 << 24) | (0x20 << 12);
        let ifc = (0x28 << 26) | (1 << 25) | (2 << 22) | (3 << 10) | 1;
        let then = (0x13 << 26) | (0x21 << 12);
        let otherwise = (0x13 << 26) | (0x22 << 12);
        let mut unit = unit_with(&[cmp, ifc, then, otherwise, 0x22 << 26], &[IDENTITY]);
        unit.float_uniforms[1] = [1.0; 4];
        unit.float_uniforms[2] = [2.0; 4];
        unit.prepare();
        let inputs: Vec<[Vec4; INPUT_REGISTERS]> = (0..12)
            .map(|i| {
                let mut input = [ZERO; INPUT_REGISTERS];
                input[0] = [if i % 2 == 0 { 1.0 } else { -1.0 }; 4];
                input
            })
            .collect();
        let outputs = run_vertices(&unit, &inputs);
        for (i, output) in outputs.iter().enumerate() {
            assert_eq!(output[0], if i % 2 == 0 { [1.0; 4] } else { [2.0; 4] });
        }
        assert!(same(&outputs, &one_by_one(&unit, &inputs)));
    }

    #[test]
    fn zero_times_infinity_stays_compiled() {
        let mul = (0x08 << 26) | (0x20 << 12);
        let dp4 = (0x02 << 26) | (0x01 << 21) | (0x20 << 12);
        let mut unit = unit_with(&[mul, dp4, 0x22 << 26], &[IDENTITY]);
        unit.float_uniforms[0] = [f32::INFINITY, 0.0, f32::NEG_INFINITY, 2.0];
        unit.prepare();
        let inputs: Vec<[Vec4; INPUT_REGISTERS]> = (0..8)
            .map(|i| {
                let mut input = [ZERO; INPUT_REGISTERS];
                input[0] = [0.0, f32::INFINITY, -0.0, i as f32];
                input
            })
            .collect();
        let outputs = run_vertices(&unit, &inputs);
        assert!(same(&outputs, &one_by_one(&unit, &inputs)));
        assert_eq!(outputs[3][0], [0.0, 0.0, 0.0, 6.0]);
        #[cfg(feature = "jit")]
        {
            let compiled = || jit::compiled(&unit, unit.decoded.as_ref().expect("prepared")).expect("compiled");
            let start = std::time::Instant::now();
            while !compiled().careful() {
                assert!(start.elapsed().as_secs() < 60, "never compiled with care");
                assert!(same(&run_vertices(&unit, &inputs), &outputs));
            }
            assert!(same(&run_vertices(&unit, &inputs), &outputs));
            assert_eq!(compiled().returned(), 0);
        }
    }

    #[test]
    fn a_loop_walks_uniforms_the_same_way() {
        let looped = (0x29 << 26) | (1 << 10);
        let add = (0x10 << 21) | (3 << 19) | (0x20 << 12) | (0x10 << 7);
        let mov = (0x13 << 26) | (0x10 << 12);
        let mut unit = unit_with(&[looped, add, mov, 0x22 << 26], &[IDENTITY]);
        unit.int_uniforms[0] = [3, 2, 1, 0];
        for (i, uniform) in unit.float_uniforms.iter_mut().enumerate() {
            *uniform = [i as f32; 4];
        }
        unit.prepare();
        let inputs = vec![[ZERO; INPUT_REGISTERS]; 5];
        let outputs = run_vertices(&unit, &inputs);
        assert_eq!(outputs[4][0], [14.0, 14.0, 14.0, 15.0]);
        assert!(same(&outputs, &one_by_one(&unit, &inputs)));
    }

    #[test]
    fn moves_an_input_to_an_output() {
        let unit = unit_with(&[0x13 << 26, 0x22 << 26], &[IDENTITY]);
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 3.0, 4.0];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn adds_two_inputs() {
        let add = 1 << 7;
        let unit = unit_with(&[add, 0x22 << 26], &[IDENTITY]);
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 3.0, 4.0];
        state.input[1] = [10.0, 20.0, 30.0, 40.0];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [11.0, 22.0, 33.0, 44.0]);
    }

    #[test]
    fn honours_the_destination_mask() {
        let descriptor = 0b1010 | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        let unit = unit_with(&[0x13 << 26, 0x22 << 26], &[descriptor]);
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 3.0, 4.0];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [1.0, 0.0, 3.0, 0.0]);
    }

    #[test]
    fn an_unwritten_temporary_has_a_w_of_one() {
        let unit = unit_with(&[(0x13 << 26) | (0x1F << 12), 0x22 << 26], &[IDENTITY]);
        let inputs = [[ZERO; INPUT_REGISTERS]];
        assert_eq!(one_by_one(&unit, &inputs)[0][0], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(run_vertices(&unit, &inputs)[0][0], [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn a_runaway_program_stops() {
        let jump = 0x2C << 26;
        let unit = unit_with(&[jump], &[IDENTITY]);
        let mut state = ShaderState::new();
        run(&unit, &mut state);
    }

    #[test]
    fn a_runaway_program_stops_the_same_compiled() {
        let mut unit = unit_with(&[0x2C << 26], &[IDENTITY]);
        unit.prepare();
        let inputs = vec![[[1.0; 4]; INPUT_REGISTERS]; 4];
        let single = one_by_one(&unit, &inputs);
        assert_compiled(&unit, &inputs, &single);
        assert!(same(&run_vertices(&unit, &inputs), &single));
    }

    #[test]
    fn a_break_outside_a_loop_stops_the_same_compiled() {
        let mut unit = unit_with(&[0x20 << 26, (0x24 << 26) | 1], &[IDENTITY]);
        unit.prepare();
        let inputs = vec![[[1.0; 4]; INPUT_REGISTERS]; 4];
        let single = one_by_one(&unit, &inputs);
        assert_compiled(&unit, &inputs, &single);
        assert!(same(&run_vertices(&unit, &inputs), &single));
    }

    #[test]
    fn a_program_too_deep_to_compile_still_shades() {
        let mut unit = unit_with(&[(0x24 << 26) | 1, 0x22 << 26], &[IDENTITY]);
        unit.prepare();
        #[cfg(feature = "jit")]
        for tier in [jit::Tier::Quick, jit::Tier::Full, jit::Tier::Careful] {
            assert!(jit::compile(unit.decoded.as_ref().expect("prepared"), 0, tier).is_err());
        }
        let inputs = vec![[[1.0; 4]; INPUT_REGISTERS]; 4];
        assert!(same(&run_vertices(&unit, &inputs), &one_by_one(&unit, &inputs)));
    }

    #[test]
    fn dot_product_broadcasts_to_every_component() {
        let dp4 = (0x02 << 26) | (1 << 7);
        let unit = unit_with(&[dp4, 0x22 << 26], &[IDENTITY]);
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 3.0, 4.0];
        state.input[1] = [1.0, 1.0, 1.0, 1.0];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [10.0; 4]);
    }

    const IDENTITY3: u32 = IDENTITY | (0b00_01_10_11 << 23);

    #[test]
    fn opcode_eight_is_multiply() {
        let mul = (0x08 << 26) | (1 << 7);
        let unit = unit_with(&[mul, 0x22 << 26], &[IDENTITY]);
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 3.0, 4.0];
        state.input[1] = [2.0, 3.0, 4.0, 5.0];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [2.0, 6.0, 12.0, 20.0]);
    }

    #[test]
    fn multiply_add_reads_a_uniform_through_its_wide_second_source() {
        let mad = (0x38 << 26) | (0x21 << 10) | (1 << 5);
        let mut unit = unit_with(&[mad, 0x22 << 26], &[IDENTITY3]);
        unit.float_uniforms[1] = [10.0, 10.0, 10.0, 10.0];
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 3.0, 4.0];
        state.input[1] = [0.5; 4];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [10.5, 20.5, 30.5, 40.5]);
    }

    #[test]
    fn inverted_multiply_add_reads_a_uniform_through_its_third_source() {
        let madi = (0x30 << 26) | (1 << 12) | (0x22 << 5);
        let mut unit = unit_with(&[madi, 0x22 << 26], &[IDENTITY3]);
        unit.float_uniforms[2] = [100.0; 4];
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 3.0, 4.0];
        state.input[1] = [2.0; 4];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [102.0, 104.0, 106.0, 108.0]);
    }

    #[test]
    fn a_loop_repeats_its_whole_body() {
        let program = [
            (0x29 << 26) | (2 << 10),
            (0x10 << 21) | (0x10 << 12),
            (0x10 << 21) | (0x10 << 12),
            (0x13 << 26) | (0x10 << 12),
            0x22 << 26,
        ];
        let mut unit = unit_with(&program, &[IDENTITY]);
        unit.int_uniforms[0] = [2, 0, 1, 0];
        let mut state = ShaderState::new();
        state.input[0] = [1.0; 4];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [6.0, 6.0, 6.0, 7.0]);
    }

    #[test]
    fn jmpu_can_jump_on_a_false_boolean() {
        let program = [
            (0x2D << 26) | (2 << 10) | 1,
            0x13 << 26,
            0x22 << 26,
        ];
        let unit = unit_with(&program, &[IDENTITY]);
        let mut state = ShaderState::new();
        state.input[0] = [1.0; 4];
        run(&unit, &mut state);
        assert_eq!(state.output[0], ZERO, "b0 is false, so the move is skipped");
    }

    #[test]
    fn uploading_a_program_decodes_it_again() {
        let mut unit = unit_with(&[0x13 << 26, 0x22 << 26], &[IDENTITY]);
        unit.prepare();
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 3.0, 4.0];
        state.input[1] = [10.0, 20.0, 30.0, 40.0];
        run(&unit, &mut state);
        assert_eq!(state.output[0], [1.0, 2.0, 3.0, 4.0]);
        unit.program_write_offset = 0;
        unit.upload_program(1 << 7);
        unit.prepare();
        run(&unit, &mut state);
        assert_eq!(state.output[0], [11.0, 22.0, 33.0, 44.0]);
    }

    #[test]
    fn uniforms_sent_as_a_run_land_as_one_word_at_a_time() {
        let mut random = Random(7, false);
        for case in 0..2000 {
            let mut runs = ShaderUnit::new();
            runs.set_float_uniform_index(0x8000_0000);
            for _ in 0..random.below(5) {
                runs.upload_float_uniform(random.next());
            }
            let wide = if random.below(2) == 0 { 0x8000_0000 } else { 0 };
            runs.set_float_uniform_index(random.below(0x80) | wide);
            for _ in 0..random.below(4) {
                runs.upload_float_uniform(random.next());
            }
            let mut words = runs.clone();
            let run: Vec<u32> = (0..random.below(60))
                .map(|_| if random.below(4) == 0 { random.float().to_bits() } else { random.next() })
                .collect();
            runs.upload_float_uniforms(&run);
            for &word in &run {
                words.upload_float_uniform(word);
            }
            assert_eq!(runs.cursors(), words.cursors(), "case {case}");
            let bits = |unit: &ShaderUnit| unit.float_uniforms.as_flattened().iter().map(|c| c.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&runs), bits(&words), "case {case}");
        }
    }

    #[test]
    fn zero_times_infinity_is_zero() {
        assert_eq!(multiply(0.0, f32::INFINITY), 0.0);
        assert!(multiply(f32::NAN, 1.0).is_nan());
    }

    #[test]
    fn a_geometry_shader_emits_triangles() {
        let setemit = |slot: u32, primitive: bool| (0x2B << 26) | (slot << 24) | ((primitive as u32) << 23);
        let emit = 0x2A << 26;
        let mov = 0x13 << 26;
        let add = 1 << 7;
        let program = [
            setemit(0, false),
            mov,
            emit,
            setemit(1, false),
            add,
            emit,
            setemit(2, true),
            mov,
            emit,
            0x22 << 26,
        ];
        let unit = unit_with(&program, &[IDENTITY]);
        let mut state = ShaderState::new();
        state.input[0] = [1.0, 2.0, 0.0, 1.0];
        state.input[1] = [10.0, 0.0, 0.0, 0.0];
        let mut emitter = Emitter::default();
        run_geometry(&unit, &mut state, &mut emitter);

        assert_eq!(emitter.triangles.len(), 1);
        let [a, b, c] = emitter.triangles[0];
        assert_eq!(a[0], [1.0, 2.0, 0.0, 1.0]);
        assert_eq!(b[0], [11.0, 2.0, 0.0, 1.0]);
        assert_eq!(c[0], [1.0, 2.0, 0.0, 1.0]);
    }
}
