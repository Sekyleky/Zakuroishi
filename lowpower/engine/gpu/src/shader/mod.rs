use serde::{Deserialize, Serialize};

pub mod isa;
mod batch;
#[cfg(feature = "gles")]
pub(crate) mod glsl;

use std::collections::HashMap;
use std::sync::Arc;

use isa::{Instruction, OpCode, OperandDescriptor};

pub const PROGRAM_SIZE: usize = 4096;
pub const DESCRIPTOR_SIZE: usize = 128;

const _: () = assert!(PROGRAM_SIZE.is_multiple_of(4) && DESCRIPTOR_SIZE.is_multiple_of(4));
pub const FLOAT_UNIFORMS: usize = 96;
pub const INPUT_REGISTERS: usize = 16;
pub const OUTPUT_REGISTERS: usize = 16;
pub const TEMP_REGISTERS: usize = 16;

fn float_uniform(staged: &[u32], wide: bool) -> Vec4 {
    if wide {
        [f32::from_bits(staged[3]), f32::from_bits(staged[2]), f32::from_bits(staged[1]), f32::from_bits(staged[0])]
    } else {
        [
            isa::decode_float24(staged[2] & 0x00FF_FFFF),
            isa::decode_float24(((staged[1] & 0x0000_FFFF) << 8) | (staged[2] >> 24)),
            isa::decode_float24(((staged[0] & 0x0000_00FF) << 16) | (staged[1] >> 16)),
            isa::decode_float24(staged[0] >> 8),
        ]
    }
}

pub type Vec4 = [f32; 4];

const DECODED_KEPT: usize = 64;

pub const ZERO: Vec4 = [0.0; 4];

pub const TEMP_START: Vec4 = [0.0, 0.0, 0.0, 1.0];

#[derive(Clone, Serialize, Deserialize)]
pub struct ShaderUnit {
    #[serde(with = "zakuro_common::serial::big")]
    pub program: Box<[u32; PROGRAM_SIZE]>,
    #[serde(with = "zakuro_common::serial::big")]
    pub descriptors: Box<[u32; DESCRIPTOR_SIZE]>,
    #[serde(with = "zakuro_common::serial::big")]
    pub float_uniforms: Box<[Vec4; FLOAT_UNIFORMS]>,
    pub int_uniforms: [[u8; 4]; 4],
    pub bool_uniforms: u16,
    pub entry_point: u32,

    pub program_write_offset: usize,
    pub descriptor_write_offset: usize,
    program_from_start: bool,
    descriptors_from_start: bool,
    float_uniform_index: usize,
    float_uniform_component: usize,
    float_uniform_wide: bool,
    float_uniform_staging: [u32; 4],
    #[serde(skip)]
    decoded: Option<Arc<Program>>,
    #[serde(skip)]
    decoded_before: HashMap<u64, Arc<Program>>,
}

impl Default for ShaderUnit {
    fn default() -> Self {
        Self::new()
    }
}

impl ShaderUnit {
    pub fn new() -> ShaderUnit {
        ShaderUnit {
            program: Box::new([0; PROGRAM_SIZE]),
            descriptors: Box::new([0; DESCRIPTOR_SIZE]),
            float_uniforms: Box::new([ZERO; FLOAT_UNIFORMS]),
            int_uniforms: [[0; 4]; 4],
            bool_uniforms: 0,
            entry_point: 0,
            program_write_offset: 0,
            descriptor_write_offset: 0,
            program_from_start: true,
            descriptors_from_start: true,
            float_uniform_index: 0,
            float_uniform_component: 0,
            float_uniform_wide: false,
            float_uniform_staging: [0; 4],
            decoded: None,
            decoded_before: HashMap::new(),
        }
    }

    pub fn upload_programs(&mut self, words: &[u32]) {
        for &word in words {
            self.upload_program(word);
        }
    }

    pub fn set_program_offset(&mut self, offset: usize) {
        self.program_from_start = offset == 0 || self.program_from_start && offset == self.program_write_offset;
        self.program_write_offset = offset;
    }

    pub fn set_descriptor_offset(&mut self, offset: usize) {
        self.descriptors_from_start = offset == 0 || self.descriptors_from_start && offset == self.descriptor_write_offset;
        self.descriptor_write_offset = offset;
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
        let fingerprint = self.fingerprint();
        let program = match self.decoded_before.get(&fingerprint) {
            Some(program) => program.clone(),
            None => {
                let program = Arc::new(Program::decode(self));
                if self.decoded_before.len() >= DECODED_KEPT {
                    self.decoded_before.clear();
                }
                self.decoded_before.insert(fingerprint, program.clone());
                program
            }
        };
        self.decoded = Some(program);
    }

    pub fn inputs_read(&self) -> u16 {
        self.decoded.as_ref().map_or(u16::MAX, |program| program.inputs)
    }

    pub fn switches_read(&self) -> u16 {
        self.decoded.as_ref().map_or(0, |program| program.switches)
    }

    pub fn fingerprint(&self) -> u64 {
        if let Some(program) = &self.decoded {
            return program.fingerprint;
        }
        let mix = |hash: u64, word: u64| (hash.rotate_left(5) ^ word).wrapping_mul(0x517C_C1B7_2722_0A95);
        let mut lanes = [0u64; 4];
        let words = self.program.as_chunks::<4>().0.iter().chain(self.descriptors.as_chunks::<4>().0);
        for chunk in words {
            for (lane, &word) in lanes.iter_mut().zip(chunk) {
                *lane = mix(*lane, word as u64);
            }
        }
        lanes.into_iter().fold(0, mix)
    }

    pub fn set_float_uniform_index(&mut self, raw: u32) {
        self.float_uniform_index = (raw & 0x7F) as usize;
        self.float_uniform_component = 0;
        self.float_uniform_wide = raw & 0x8000_0000 != 0;
    }

    pub fn upload_float_uniforms(&mut self, mut words: &[u32]) {
        while self.float_uniform_component != 0 && !words.is_empty() {
            self.upload_float_uniform(words[0]);
            words = &words[1..];
        }
        let size = if self.float_uniform_wide { 4 } else { 3 };
        let whole = words.len() / size * size;
        for staged in words[..whole].chunks_exact(size) {
            self.store_float_uniform(staged);
        }
        for &word in &words[whole..] {
            self.upload_float_uniform(word);
        }
    }

    pub fn uploads_nothing_new(&self, raw: u32, words: &[u32]) -> bool {
        let wide = raw & 0x8000_0000 != 0;
        let size = if wide { 4 } else { 3 };
        words.len().is_multiple_of(size)
            && words.chunks(size).enumerate().all(|(i, staged)| {
                let value = float_uniform(staged, wide);
                self.float_uniforms.get((raw & 0x7F) as usize + i).is_some_and(|old| old.map(f32::to_bits) == value.map(f32::to_bits))
            })
    }

    pub fn upload_float_uniform(&mut self, word: u32) {
        let needed = if self.float_uniform_wide { 4 } else { 3 };
        if self.float_uniform_component < 4 {
            self.float_uniform_staging[self.float_uniform_component] = word;
        }
        self.float_uniform_component += 1;
        if self.float_uniform_component < needed {
            return;
        }

        let staged = self.float_uniform_staging;
        self.float_uniform_component = 0;
        self.store_float_uniform(&staged);
    }

    fn store_float_uniform(&mut self, staged: &[u32]) {
        let value = float_uniform(staged, self.float_uniform_wide);

        if value.iter().any(|c| c.is_nan()) {
            log::trace!(
                target: "zakuro_gpu::shader::nan",
                "uniform c{} set to NaN {value:?} from {:08X?} ({} bit)",
                self.float_uniform_index,
                staged,
                if self.float_uniform_wide { 32 } else { 24 },
            );
        }
        if self.float_uniform_index < FLOAT_UNIFORMS {
            self.float_uniforms[self.float_uniform_index] = value;
        }
        self.float_uniform_index += 1;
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
    ops: Ops,
    inputs: u16,
    outputs: u16,
    fingerprint: u64,
    pub(crate) switches: u16,
    pub(crate) key: Option<u64>,
}

impl Program {
    fn decode(unit: &ShaderUnit) -> Program {
        let used = unit.program.iter().rposition(|&word| word != 0).map_or(0, |last| last + 1);
        let decode = |&word: &u32| Op::decode(Instruction(word), &unit.descriptors);
        let ops = Ops { ops: unit.program[..used].iter().map(decode).collect(), zero: decode(&0) };
        let (mut inputs, mut outputs, mut switches) = (0u16, 0u16, 0u16);
        for op in ops.ops.iter().chain((used < PROGRAM_SIZE).then_some(&ops.zero)) {
            if matches!(op.opcode, OpCode::CallU | OpCode::IfU | OpCode::JmpU) {
                switches |= 1 << op.instruction.bool_index();
            }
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
        let key = (unit.program_from_start && unit.descriptors_from_start).then(|| {
            let words = unit.program[..unit.program_write_offset].iter().chain(&unit.descriptors[..unit.descriptor_write_offset]);
            words.flat_map(|word| word.to_le_bytes()).fold(0xCBF2_9CE4_8422_2325, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x100_0000_01B3))
        });
        Program { ops, inputs, outputs, fingerprint: unit.fingerprint(), switches, key }
    }
}

struct Ops {
    ops: Box<[Op]>,
    zero: Op,
}

impl Ops {
    fn len(&self) -> usize {
        PROGRAM_SIZE
    }
}

impl std::ops::Index<usize> for Ops {
    type Output = Op;

    fn index(&self, at: usize) -> &Op {
        match self.ops.get(at) {
            Some(op) => op,
            None if at < PROGRAM_SIZE => &self.zero,
            None => panic!("op {at} past the program"),
        }
    }
}

pub fn run_vertices(unit: &ShaderUnit, inputs: &[[Vec4; INPUT_REGISTERS]]) -> Vec<[Vec4; OUTPUT_REGISTERS]> {
    let decoded;
    let program = match &unit.decoded {
        Some(program) => program.as_ref(),
        None => {
            decoded = Program::decode(unit);
            &decoded
        }
    };
    let trace_nan = log::log_enabled!(target: "zakuro_gpu::shader::nan", log::Level::Trace);
    let mut outputs = vec![[ZERO; OUTPUT_REGISTERS]; inputs.len()];
    let (mut blocks, mut forks) = (Vec::with_capacity(16), Vec::new());
    let mut state = ShaderState::new();
    for (inputs, outputs) in inputs.chunks(batch::LANES).zip(outputs.chunks_mut(batch::LANES)) {
        if !trace_nan {
            batch::run(unit, program, inputs, outputs, &mut blocks, &mut forks);
            continue;
        }
        for (input, output) in inputs.iter().zip(outputs.iter_mut()) {
            state.input = *input;
            execute(unit, program, &mut state, None);
            *output = state.output;
        }
    }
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
        batch::run_geometry(unit, program, inputs, &mut emitters, &mut blocks, &mut forks);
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

    #[test]
    fn a_burst_of_uniforms_lands_as_word_by_word() {
        let words: Vec<u32> = (0..29u32).map(|i| i.wrapping_mul(0x9E37_79B9) ^ 0x3F80_0000).collect();
        for raw in [5, 0x8000_0007] {
            let (mut burst, mut single) = (ShaderUnit::new(), ShaderUnit::new());
            for unit in [&mut burst, &mut single] {
                unit.set_float_uniform_index(raw);
                unit.upload_float_uniform(words[0]);
            }
            burst.upload_float_uniforms(&words[1..]);
            for &word in &words[1..] {
                single.upload_float_uniform(word);
            }
            assert_eq!(burst.float_uniforms.map(|v| v.map(f32::to_bits)), single.float_uniforms.map(|v| v.map(f32::to_bits)));
            assert_eq!((burst.float_uniform_index, burst.float_uniform_component), (single.float_uniform_index, single.float_uniform_component));
        }
    }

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

    struct Random(u64);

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

    fn same(a: &[[Vec4; OUTPUT_REGISTERS]], b: &[[Vec4; OUTPUT_REGISTERS]]) -> bool {
        let same = |x: f32, y: f32| (x.is_nan() && y.is_nan()) || x.to_bits() == y.to_bits();
        a.len() == b.len() && a.iter().flatten().flatten().zip(b.iter().flatten().flatten()).all(|(&x, &y)| same(x, y))
    }

    #[test]
    fn batches_shade_like_the_interpreter() {
        let mut random = Random(1);
        let arithmetic = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x12, 0x13];
        let inverted = [0x18, 0x19, 0x1A, 0x1B];
        for _ in 0..300 {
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
            assert!(same(&run_vertices(&unit, &inputs), &one_by_one(&unit, &inputs)), "program {program:08X?}");
        }
    }

    #[test]
    fn batches_that_branch_apart_shade_like_the_interpreter() {
        let mut random = Random(3);
        let arithmetic = [0x00, 0x01, 0x02, 0x03, 0x08, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x13];
        for _ in 0..300 {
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
            assert!(same(&run_vertices(&unit, &inputs), &one_by_one(&unit, &inputs)), "program {program:08X?}");
        }
    }

    #[test]
    #[ignore]
    fn batch_speed() {
        let mut random = Random(7);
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
            (0..80_000).map(|_| std::array::from_fn(|_| std::array::from_fn(|_| (random.next() % 100) as f32 / 50.0))).collect();
        let instructions = (program.len() - 1) as f64 * inputs.len() as f64;
        let start = std::time::Instant::now();
        let wide = run_vertices(&unit, &inputs);
        let batched = start.elapsed().as_secs_f64();
        let start = std::time::Instant::now();
        let single = one_by_one(&unit, &inputs);
        let alone = start.elapsed().as_secs_f64();
        assert!(same(&wide, &single));
        println!(
            "batched {:.2} ns an instruction a vertex, one by one {:.2}",
            batched * 1e9 / instructions,
            alone * 1e9 / instructions
        );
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
