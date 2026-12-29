use std::collections::HashMap;
use std::mem::{offset_of, MaybeUninit};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, AbiParam, Block, FuncRef, Function, InstBuilder, MemFlagsData, Value};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module};

use super::batch::Triangle;
use super::isa::OpCode;
use super::{if_ranges, registers, to_rows, Op, Operand, Program, Rows, ShaderUnit, Vec4};
use super::{FLOAT_UNIFORMS, INPUT_REGISTERS, OUTPUT_REGISTERS, PROGRAM_SIZE, TEMP_REGISTERS};

const LANES: usize = super::QUAD;

const BUDGET: i64 = 0x10000;

const MOST_STATES: usize = 16_384;

const DEEPEST: usize = 16;

const KEPT: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Tier {
    Quick,
    Full,
    Careful,
}

const HOT: u64 = 4096;

#[repr(C, align(16))]
pub(super) struct Context {
    inputs: Rows,
    outputs: Rows,
    scratch: [f32; LANES],
    rows: [MaybeUninit<[[f32; LANES]; 4]>; FLOAT_UNIFORMS],
    table: [MaybeUninit<Vec4>; FLOAT_UNIFORMS + 1],
    bools: u32,
    ints: [[u8; 4]; 4],
    emitted: *mut Emitted,
}

impl Context {
    fn new(unit: &ShaderUnit, compiled: &Compiled) -> Context {
        let mut context = Context {
            inputs: [[[0.0; LANES]; 4]; INPUT_REGISTERS],
            outputs: [[[0.0; LANES]; 4]; OUTPUT_REGISTERS],
            scratch: [0.0; LANES],
            rows: [MaybeUninit::uninit(); FLOAT_UNIFORMS],
            table: [MaybeUninit::uninit(); FLOAT_UNIFORMS + 1],
            bools: unit.bool_uniforms as u32,
            ints: unit.int_uniforms,
            emitted: std::ptr::null_mut(),
        };
        let mut direct = compiled.uniforms.direct;
        while direct != 0 {
            let i = direct.trailing_zeros() as usize;
            context.rows[i].write(unit.float_uniforms[i].map(|component| [component; LANES]));
            direct &= direct - 1;
        }
        if compiled.uniforms.indexed {
            for (kept, uniform) in context.table.iter_mut().zip(unit.float_uniforms.iter().chain([&super::ZERO])) {
                kept.write(*uniform);
            }
        }
        context
    }
}

#[derive(Clone, Copy, Default)]
struct Uniforms {
    direct: u128,
    indexed: bool,
}

pub(super) struct Emitted {
    outputs: u16,
    slot: [usize; LANES],
    completes: [bool; LANES],
    slots: [Triangle; LANES],
    triangles: [Vec<Triangle>; LANES],
}

impl Emitted {
    fn new(outputs: u16) -> Emitted {
        Emitted {
            outputs,
            slot: [0; LANES],
            completes: [false; LANES],
            slots: [[[[0.0; 4]; OUTPUT_REGISTERS]; 3]; LANES],
            triangles: std::array::from_fn(|_| Vec::new()),
        }
    }
}

extern "C" fn exp2(context: *mut Context) {
    let scratch = unsafe { &mut (*context).scratch };
    *scratch = scratch.map(f32::exp2);
}

extern "C" fn log2(context: *mut Context) {
    let scratch = unsafe { &mut (*context).scratch };
    *scratch = scratch.map(f32::log2);
}

extern "C" fn set_emit(context: *mut Context, slot: u32, completes: u32) {
    let Some(emitted) = (unsafe { (*context).emitted.as_mut() }) else { return };
    emitted.slot = [slot as usize; LANES];
    emitted.completes = [completes != 0; LANES];
}

extern "C" fn emit(context: *mut Context) {
    let (outputs, emitted) = unsafe { (&(*context).outputs, (*context).emitted.as_mut()) };
    let Some(emitted) = emitted else { return };
    let written = emitted.outputs;
    let lanes = emitted.slots.iter_mut().zip(&mut emitted.triangles).zip(emitted.slot.iter().zip(&emitted.completes));
    for (lane, ((slots, triangles), (&slot, &completes))) in lanes.enumerate() {
        for register in (0..OUTPUT_REGISTERS).filter(|register| written & (1 << register) != 0) {
            slots[slot][register] = std::array::from_fn(|component| outputs[register][component][lane]);
        }
        if completes {
            triangles.push(*slots);
        }
    }
}

pub(super) struct Compiled {
    module: Option<JITModule>,
    function: unsafe extern "C" fn(*mut Context) -> u32,
    tier: Tier,
    #[cfg(test)]
    bytes: usize,
    uniforms: Uniforms,
    upgrading: AtomicBool,
    runs: AtomicU64,
    returned: AtomicU64,
    nans: AtomicU64,
    parted: AtomicU64,
    given_up: AtomicBool,
}

// SAFETY: the code is never written again, and freed only once no one has it
unsafe impl Send for Compiled {}
unsafe impl Sync for Compiled {}

impl Drop for Compiled {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            unsafe { module.free_memory() };
        }
    }
}

const PARTED: i64 = 1;
const NAN: i64 = 2;

impl Compiled {
    fn run(&self, context: &mut Context) -> bool {
        // SAFETY: the function was compiled for a context laid out like this one, which outlives the call
        let gave = unsafe { (self.function)(context) } as i64;
        match gave {
            PARTED => self.parted.fetch_add(1, Ordering::Relaxed),
            NAN => self.nans.fetch_add(1, Ordering::Relaxed),
            _ => return true,
        };
        false
    }

    fn wants_care(&self) -> bool {
        let nans = self.nans.load(Ordering::Relaxed);
        nans >= 16 && nans * 32 > self.runs.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn parted(&self) -> u64 {
        self.parted.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(super) fn careful(&self) -> bool {
        self.tier == Tier::Careful
    }

    #[cfg(test)]
    pub(super) fn returned(&self) -> u64 {
        self.returned.load(Ordering::Relaxed)
    }

    fn counted(&self, runs: u64, returned: u64) {
        let runs = self.runs.fetch_add(runs, Ordering::Relaxed) + runs;
        let returned = self.returned.fetch_add(returned, Ordering::Relaxed) + returned;
        let returned = returned.saturating_sub(self.nans.load(Ordering::Relaxed));
        if runs >= 64 && returned * 4 > runs && !self.given_up.swap(true, Ordering::Relaxed) {
            log::debug!(target: "zakuro_gpu::shader::jit", "a program whose vertices part ways {returned} times in {runs} goes back to the interpreter");
        }
    }
}

fn enabled() -> bool {
    if let Some(options) = crate::backend::renderer_options() { return options.cpu_shader_jit; }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("ZAKURO_SHADER_JIT").map_or(true, |value| value != "0"))
}

enum Slot {
    Compiling,
    Done(Option<Arc<Compiled>>),
}

type SlotKey = (u64, u32);

fn codes() -> std::sync::MutexGuard<'static, HashMap<SlotKey, Slot>> {
    static KEPT: OnceLock<Mutex<HashMap<SlotKey, Slot>>> = OnceLock::new();
    KEPT.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn shares_code() -> bool {
    crate::backend::renderer_options().is_some_and(|options| options.share_vertex_code)
}

fn slot_key(program: &Program, entry: u32, shares: bool) -> SlotKey {
    let shared = if shares { program.code_key(entry) } else { None };
    (shared.unwrap_or(program.fingerprint), entry)
}

fn key_in(slots: &HashMap<SlotKey, Slot>, program: &Program, entry: u32, shares: bool) -> SlotKey {
    let own = slot_key(program, entry, shares);
    if shares || slots.contains_key(&own) {
        return own;
    }
    let scanned = slot_key(program, entry, true);
    if slots.contains_key(&scanned) { scanned } else { own }
}

pub(super) fn pending(unit: &ShaderUnit, program: &Program) -> bool {
    if !enabled() {
        return false;
    }
    let slots = codes();
    matches!(slots.get(&key_in(&slots, program, unit.entry_point, shares_code())), Some(Slot::Compiling))
}

pub(super) fn compiled(unit: &ShaderUnit, program: &Arc<Program>) -> Option<Arc<Compiled>> {
    if !enabled() {
        return None;
    }
    let mut kept = codes();
    let key = key_in(&kept, program, unit.entry_point, shares_code());
    match kept.get(&key) {
        Some(Slot::Done(found)) => {
            let found = found.clone().filter(|compiled| !compiled.given_up.load(Ordering::Relaxed))?;
            let better = match found.tier {
                Tier::Quick | Tier::Full if found.wants_care() => Some(Tier::Careful),
                Tier::Quick if found.runs.load(Ordering::Relaxed) >= HOT => Some(Tier::Full),
                _ => None,
            };
            if let Some(tier) = better.filter(|_| !found.upgrading.swap(true, Ordering::Relaxed)) {
                drop(kept);
                upgrade(program.clone(), key, found.clone(), tier);
            }
            return Some(found);
        }
        Some(Slot::Compiling) => {
            drop(kept);
            queue().promote(key);
            return None;
        }
        None => {}
    }
    if kept.len() >= KEPT {
        kept.clear();
    }
    if cfg!(test) {
        let found = compile_logged(program, key.1, Tier::Full);
        kept.insert(key, Slot::Done(found.clone()));
        return found;
    }
    kept.insert(key, Slot::Compiling);
    drop(kept);
    let record = saving().then(|| Saved::of(unit, (program.fingerprint, unit.entry_point)));
    queue().push(Job { source: Source::Ready(program.clone()), key, record, warm: false, tier: Tier::Quick, quick: None });
    None
}

fn upgrade(program: Arc<Program>, key: SlotKey, quick: Arc<Compiled>, tier: Tier) {
    queue().push(Job { source: Source::Ready(program), key, record: None, warm: false, tier, quick: Some(quick) });
}

struct Job {
    source: Source,
    key: SlotKey,
    record: Option<Saved>,
    warm: bool,
    tier: Tier,
    quick: Option<Arc<Compiled>>,
}

enum Source {
    Ready(Arc<Program>),
    Saved(Saved),
}

struct Queue {
    jobs: Mutex<[std::collections::VecDeque<Job>; 3]>,
    ready: std::sync::Condvar,
}

impl Queue {
    fn new() -> Queue {
        Queue { jobs: Mutex::new(Default::default()), ready: std::sync::Condvar::new() }
    }

    fn push(&self, job: Job) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let line = if job.warm { 2 } else if job.quick.is_some() { 1 } else { 0 };
        jobs[line].push_back(job);
        drop(jobs);
        self.ready.notify_all();
    }

    fn promote(&self, key: SlotKey) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(at) = jobs[2].iter().position(|job| job.key == key) else { return };
        let Some(mut job) = jobs[2].remove(at) else { return };
        job.tier = Tier::Quick;
        jobs[0].push_front(job);
        drop(jobs);
        self.ready.notify_all();
    }

    fn take(&self, warms: impl Fn() -> bool) -> Job {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let lines = if warms() { 3 } else { 1 };
            if let Some(job) = jobs[..lines].iter_mut().find_map(std::collections::VecDeque::pop_front) {
                return job;
            }
            jobs = self.ready.wait(jobs).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn takes_warm_jobs(worker: usize, playing: bool) -> bool {
    worker == 0 || !playing
}

fn queue() -> &'static Arc<Queue> {
    const WORKERS: usize = 2;
    static QUEUE: OnceLock<Arc<Queue>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let queue = Arc::new(Queue::new());
        for worker in 0..WORKERS {
            let queue = queue.clone();
            let spawned = std::thread::Builder::new().name("shader jit".to_owned()).spawn(move || {
                crate::threads::background_jit(worker);
                loop {
                    let Job { source, key, record, warm, tier, quick } = queue.take(|| takes_warm_jobs(worker, crate::playing()));
                    let program = match source {
                        Source::Ready(program) => program,
                        Source::Saved(saved) => Arc::new(Program::from_saved(&saved.program, &saved.descriptors)),
                    };
                    let found = compile_logged(&program, key.1, tier);
                    crate::count_compile_work(crate::COMPILED_PROGRAMS, 1);
                    if let (Some(record), Some(_)) = (record, &found) {
                        record_saved(record);
                    }
                    match quick {
                        Some(quick) => {
                            let mut kept = codes();
                            let given_up = quick.given_up.load(Ordering::Relaxed);
                            if found.is_some() && !given_up && matches!(kept.get(&key), Some(Slot::Done(Some(current))) if Arc::ptr_eq(current, &quick)) {
                                kept.insert(key, Slot::Done(found));
                            }
                        }
                        None => {
                            codes().insert(key, Slot::Done(found));
                        }
                    }
                    if warm {
                        warmed_one();
                    }
                }
            });
            if let Err(error) = spawned {
                log::warn!("could not start a shader compiler, {error}");
            }
        }
        queue
    })
}

fn compile_logged(program: &Program, entry: u32, tier: Tier) -> Option<Arc<Compiled>> {
    crate::PROGRAMS_COMPILED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let start = std::time::Instant::now();
    let found = match compile(program, entry, tier) {
        Ok(compiled) => Some(Arc::new(compiled)),
        Err(error) => {
            log::debug!(target: "zakuro_gpu::shader::jit", "the program {:016X} at {entry} is not compiled, {error}", program.fingerprint);
            None
        }
    };
    log::trace!(
        target: "zakuro_gpu::shader::jit",
        "the program {:016X} at {entry} took {:?} {tier:?}, {} instructions",
        program.fingerprint,
        start.elapsed(),
        program.ops.iter().filter(|op| op.opcode != OpCode::Nop && op.instruction.0 != 0).count()
    );
    found
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_quads(
    compiled: &Compiled,
    unit: &ShaderUnit,
    program: &Program,
    start: &[Vec4; INPUT_REGISTERS],
    count: usize,
    mut load: impl FnMut(usize, u16, &mut Rows),
    mut store: impl FnMut(usize, u16, &Rows),
    mut fallback: impl FnMut(&Rows, &mut Rows),
) {
    let mut context = Context::new(unit, compiled);
    for register in registers(program.inputs) {
        context.inputs[register] = start[register].map(|component| [component; LANES]);
    }
    let (mut runs, mut returned) = (0, 0);
    for first in (0..count).step_by(LANES) {
        load(first, program.inputs, &mut context.inputs);
        runs += 1;
        if !compiled.run(&mut context) {
            returned += 1;
            fallback(&context.inputs, &mut context.outputs);
        }
        store(first, program.outputs, &context.outputs);
    }
    compiled.counted(runs, returned);
}

pub(super) fn run_geometry(
    compiled: &Compiled,
    unit: &ShaderUnit,
    program: &Program,
    inputs: &[[Vec4; INPUT_REGISTERS]],
    triangles: &mut Vec<Vec<Triangle>>,
    mut fallback: impl FnMut(&[[Vec4; INPUT_REGISTERS]], &mut Vec<Vec<Triangle>>),
) {
    let mut context = Context::new(unit, compiled);
    let (mut runs, mut returned) = (0, 0);
    for inputs in inputs.chunks(LANES) {
        to_rows(program.inputs, inputs, &mut context.inputs);
        let mut emitted = Emitted::new(program.outputs);
        context.emitted = &mut emitted;
        runs += 1;
        let ran = compiled.run(&mut context);
        context.emitted = std::ptr::null_mut();
        if ran {
            triangles.extend(emitted.triangles.into_iter().take(inputs.len()));
        } else {
            returned += 1;
            fallback(inputs, triangles);
        }
    }
    compiled.counted(runs, returned);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Frame {
    end: u32,
    return_address: u32,
    start: u32,
    integer: Option<u32>,
}

type State = (u32, Vec<Frame>);

#[derive(Clone, Copy)]
enum Step {
    Finish,
    Leave(usize),
    Iterate { integer: u32, level: usize, again: usize, done: usize },
    Run { pc: u32, depth: usize, next: usize },
    Uniform { pc: u32, taken: usize, other: usize },
    Conditional { pc: u32, taken: usize, other: usize, parted: Option<(Parted, usize)> },
}

#[derive(Clone, Copy)]
enum Parted {
    Bodies([(u32, u32); 2]),
    Ahead { lands: u32, end: u32 },
}

impl Step {
    fn onward(&self) -> impl Iterator<Item = usize> {
        let (first, second, third) = match *self {
            Step::Finish => (None, None, None),
            Step::Leave(next) | Step::Run { next, .. } => (Some(next), None, None),
            Step::Iterate { again, done, .. } => (Some(again), Some(done), None),
            Step::Uniform { taken, other, .. } => (Some(taken), Some(other), None),
            Step::Conditional { taken, other, parted, .. } => (Some(taken), Some(other), parted.map(|(_, next)| next)),
        };
        first.into_iter().chain(second).chain(third)
    }
}

struct Graph {
    steps: Vec<Step>,
    into: Vec<u32>,
    branched: Vec<bool>,
    order: Vec<usize>,
}

impl Graph {
    fn explore(program: &Program, entry: u32) -> Option<Graph> {
        let first: State = (entry, Vec::new());
        let mut index = HashMap::from([(first.clone(), 0)]);
        let mut states = vec![first];
        let mut steps = vec![None];
        let (mut into, mut branched) = (vec![1], vec![false]);
        let mut unplanned = vec![0];
        let mut masked = 0;
        while let Some(at) = unplanned.pop() {
            let state = states[at].clone();
            let mut reach = |state: State, branch: bool| -> Option<usize> {
                let found = match index.get(&state) {
                    Some(&found) => found,
                    None => {
                        if states.len() > MOST_STATES {
                            return None;
                        }
                        let found = states.len();
                        index.insert(state.clone(), found);
                        states.push(state);
                        steps.push(None);
                        into.push(0);
                        branched.push(false);
                        unplanned.push(found);
                        found
                    }
                };
                into[found] += 1;
                branched[found] |= branch;
                Some(found)
            };
            let step = plan(program, &state, &mut masked, &mut reach)?;
            steps[at] = Some(step);
        }
        let steps: Vec<Step> = steps.into_iter().map(|step| step.expect("every state planned")).collect();
        let mut seen = vec![false; steps.len()];
        let mut order = Vec::with_capacity(steps.len());
        let mut walk = vec![(0, steps[0].onward())];
        seen[0] = true;
        while let Some((at, onward)) = walk.last_mut() {
            match onward.find(|&next| !seen[next]) {
                Some(next) => {
                    seen[next] = true;
                    walk.push((next, steps[next].onward()));
                }
                None => {
                    order.push(*at);
                    walk.pop();
                }
            }
        }
        order.reverse();
        Some(Graph { steps, into, branched, order })
    }
}

fn plan(program: &Program, (pc, frames): &State, masked: &mut usize, reach: &mut impl FnMut(State, bool) -> Option<usize>) -> Option<Step> {
    let (mut pc, mut frames) = (*pc, frames.clone());
    let depth = frames.len();
    while let Some(top) = frames.last().copied() {
        if pc != top.end {
            break;
        }
        if let Some(integer) = top.integer {
            let level = frames.len() - 1;
            let again = reach((top.start, frames.clone()), false)?;
            frames.pop();
            let done = reach((top.return_address, frames), true)?;
            return Some(Step::Iterate { integer, level, again, done });
        }
        pc = top.return_address;
        frames.pop();
    }
    if frames.len() != depth {
        return Some(Step::Leave(reach((pc, frames), false)?));
    }
    if pc as usize >= PROGRAM_SIZE {
        return Some(Step::Finish);
    }
    let op = &program.ops[pc as usize];
    let next = pc + 1;
    match op.opcode {
        OpCode::End => Some(Step::Finish),
        OpCode::Loop => {
            if depth >= DEEPEST {
                return None;
            }
            let integer = op.instruction.integer_index() & 3;
            let (last, _) = op.instruction.flow_target();
            frames.push(Frame { end: last + 1, return_address: last + 1, start: next, integer: Some(integer) });
            Some(Step::Run { pc, depth, next: reach((next, frames), false)? })
        }
        OpCode::Call
        | OpCode::CallU
        | OpCode::CallC
        | OpCode::JmpC
        | OpCode::JmpU
        | OpCode::IfC
        | OpCode::IfU
        | OpCode::Break
        | OpCode::BreakC => {
            let taken = branch(op, pc, true, &frames);
            if taken.1.len() > DEEPEST {
                return None;
            }
            let other = branch(op, pc, false, &frames);
            match op.opcode {
                OpCode::Call | OpCode::Break => Some(Step::Run { pc, depth, next: reach(taken, false)? }),
                OpCode::CallU | OpCode::IfU | OpCode::JmpU => {
                    Some(Step::Uniform { pc, taken: reach(taken, true)?, other: reach(other, true)? })
                }
                _ => {
                    let (taken, other) = (reach(taken, true)?, reach(other, true)?);
                    let parted = match parted(program, op, pc, &frames, masked) {
                        Some((parted, next)) => Some((parted, reach((next, frames), false)?)),
                        None => None,
                    };
                    Some(Step::Conditional { pc, taken, other, parted })
                }
            }
        }
        _ => Some(Step::Run { pc, depth, next: reach((next, frames), false)? }),
    }
}

fn parted(program: &Program, op: &Op, pc: u32, frames: &[Frame], masked: &mut usize) -> Option<(Parted, u32)> {
    let (destination, count) = op.instruction.flow_target();
    let parted = match op.opcode {
        OpCode::IfC => {
            let (then, otherwise, next) = if_ranges(pc, destination, count);
            (program.maskable(then, 0, &[]) && program.maskable(otherwise, 0, &[])).then_some((Parted::Bodies([then, otherwise]), next))
        }
        OpCode::CallC => {
            let routine = (destination, destination + count);
            program.maskable(routine, 0, &[]).then_some((Parted::Bodies([routine, (pc + 1, pc + 1)]), pc + 1))
        }
        OpCode::JmpC if destination > pc => {
            let end = program.ahead(pc, destination)?;
            frames.last().is_none_or(|top| !(pc + 1..end).contains(&top.end)).then_some((Parted::Ahead { lands: destination, end }, end))
        }
        _ => None,
    }?;
    let size = match parted.0 {
        Parted::Bodies([first, second]) => (first.1 - first.0 + second.1 - second.0) as usize,
        Parted::Ahead { end, .. } => (end - pc - 1) as usize,
    };
    *masked += size;
    (*masked <= MOST_STATES).then_some(parted)
}

struct Helpers {
    exp2: FuncRef,
    log2: FuncRef,
    set_emit: FuncRef,
    emit: FuncRef,
}

pub(super) fn compile(program: &Program, entry: u32, tier: Tier) -> Result<Compiled, String> {
    let mut flags = settings::builder();
    let verify = if cfg!(debug_assertions) { "true" } else { "false" };
    let allocator = match tier {
        Tier::Quick => "single_pass",
        Tier::Full | Tier::Careful => "backtracking",
    };
    let flagged = [
        ("opt_level", "none"),
        ("use_colocated_libcalls", "false"),
        ("is_pic", "false"),
        ("enable_verifier", verify),
        ("regalloc_algorithm", allocator),
        ("enable_probestack", "true"),
        ("probestack_strategy", "inline"),
    ];
    for (name, value) in flagged {
        flags.set(name, value).map_err(|error| format!("{name}, {error}"))?;
    }
    let isa = cranelift_native::builder()?.finish(settings::Flags::new(flags)).map_err(|error| error.to_string())?;
    if isa.pointer_type() != types::I64 {
        return Err("the host's pointers are not 64-bit".to_owned());
    }
    let mut builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
    let helpers: [(&str, *const u8); 4] = [
        ("zakuro_exp2", exp2 as *const u8),
        ("zakuro_log2", log2 as *const u8),
        ("zakuro_set_emit", set_emit as *const u8),
        ("zakuro_emit", emit as *const u8),
    ];
    for (name, pointer) in helpers {
        builder.symbol(name, pointer);
    }
    let mut module = JITModule::new(builder);
    let pointer = types::I64;

    let mut on_context = module.make_signature();
    on_context.params.push(AbiParam::new(pointer));
    let mut on_slot = on_context.clone();
    on_slot.params.extend([AbiParam::new(types::I32), AbiParam::new(types::I32)]);
    let mut declare = |name: &str, signature| module.declare_function(name, Linkage::Import, signature).map_err(|error| error.to_string());
    let ids = [
        declare("zakuro_exp2", &on_context)?,
        declare("zakuro_log2", &on_context)?,
        declare("zakuro_set_emit", &on_slot)?,
        declare("zakuro_emit", &on_context)?,
    ];

    let mut context = module.make_context();
    context.func.signature.params.push(AbiParam::new(pointer));
    context.func.signature.returns.push(AbiParam::new(types::I32));
    let mut functions = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut functions);
    let [exp2, log2, set_emit, emit] = ids.map(|id| module.declare_func_in_func(id, builder.func));
    let helpers = Helpers { exp2, log2, set_emit, emit };

    let uniforms = Compiler::build(&mut builder, program, entry, helpers, tier == Tier::Careful).ok_or("it goes too many ways or too deep")?;
    builder.seal_all_blocks();
    builder.finalize(module.target_config());

    let id = module.declare_function("shader", Linkage::Export, &context.func.signature).map_err(|error| error.to_string())?;
    let dump = std::env::var_os("ZAKURO_SHADER_JIT_DUMP").is_some();
    context.set_disasm(dump);
    module.define_function(id, &mut context).map_err(|error| format!("{error:?}"))?;
    if let Some(code) = context.compiled_code().and_then(|code| code.vcode.clone()).filter(|_| dump) {
        eprintln!("{code}");
    }
    #[cfg(test)]
    let bytes = context.compiled_code().map_or(0, |code| code.code_buffer().len());
    module.clear_context(&mut context);
    module.finalize_definitions().map_err(|error| error.to_string())?;
    let code = module.get_finalized_function(id);
    let function = unsafe { std::mem::transmute::<*const u8, unsafe extern "C" fn(*mut Context) -> u32>(code) };
    Ok(Compiled {
        module: Some(module),
        function,
        tier,
        #[cfg(test)]
        bytes,
        uniforms,
        upgrading: AtomicBool::new(false),
        runs: AtomicU64::new(0),
        returned: AtomicU64::new(0),
        nans: AtomicU64::new(0),
        parted: AtomicU64::new(0),
        given_up: AtomicBool::new(false),
    })
}

fn constant() -> MemFlagsData {
    MemFlagsData::trusted().with_readonly()
}

struct Compiler<'a, 'b, 'c> {
    builder: &'a mut FunctionBuilder<'b>,
    program: &'c Program,
    helpers: Helpers,
    context: Value,
    table: Value,
    outside: Value,
    temps: [[Variable; 4]; TEMP_REGISTERS],
    outputs: [[Variable; 4]; OUTPUT_REGISTERS],
    address: [Variable; 2],
    loop_counter: Variable,
    conditions: [Variable; 2],
    repeats: [Variable; DEEPEST],
    budget: Variable,
    counted: bool,
    graph: Graph,
    blocks: Vec<Option<Block>>,
    done: Vec<bool>,
    awaited: Vec<u32>,
    landing: Vec<usize>,
    checks: Vec<(Block, usize)>,
    give_back: Block,
    mask: Option<Value>,
    careful: bool,
    nan: Variable,
    unchecked: Vec<Value>,
    negated: Vec<(Value, Value)>,
    reciprocals: Vec<(Value, Value)>,
    covered: Vec<Value>,
    numbers: Vec<Value>,
    uniforms: Uniforms,
    indexed: Vec<((Value, i64), [Value; 4])>,
    lanes: Vec<(Value, [Value; LANES])>,
}

impl<'a, 'b, 'c> Compiler<'a, 'b, 'c> {
    fn build(builder: &'a mut FunctionBuilder<'b>, program: &'c Program, entry: u32, helpers: Helpers, careful: bool) -> Option<Uniforms> {
        let graph = Graph::explore(program, entry)?;
        let start = builder.create_block();
        builder.append_block_params_for_function_params(start);
        let give_back = builder.create_block();
        builder.switch_to_block(start);
        let context = builder.block_params(start)[0];
        let table = builder.ins().iadd_imm_s(context, offset_of!(Context, table) as i64);
        let outside = builder.ins().iconst(types::I32, FLOAT_UNIFORMS as i64);
        let vector = |builder: &mut FunctionBuilder, value: f32| {
            let scalar = builder.ins().f32const(value);
            builder.ins().splat(types::F32X4, scalar)
        };
        let zero = vector(builder, 0.0);
        let one = vector(builder, 1.0);
        let declare = |builder: &mut FunctionBuilder, ty, value: Value| {
            let variable = builder.declare_var(ty);
            builder.def_var(variable, value);
            variable
        };
        let temps = std::array::from_fn(|_| std::array::from_fn(|component| declare(builder, types::F32X4, if component == 3 { one } else { zero })));
        let outputs = std::array::from_fn(|_| std::array::from_fn(|_| declare(builder, types::F32X4, zero)));
        let none = builder.ins().iconst(types::I32, 0);
        let lanes_none = builder.ins().splat(types::I32X4, none);
        let address = std::array::from_fn(|_| declare(builder, types::I32X4, lanes_none));
        let conditions = std::array::from_fn(|_| declare(builder, types::I32X4, lanes_none));
        let loop_counter = declare(builder, types::I32, none);
        let repeats = std::array::from_fn(|_| declare(builder, types::I32, none));
        let full = builder.ins().iconst(types::I32, BUDGET);
        let budget = declare(builder, types::I32, full);
        let nan = declare(builder, types::F32X4, zero);

        let mut compiler = Compiler {
            builder,
            program,
            helpers,
            context,
            table,
            outside,
            temps,
            outputs,
            address,
            loop_counter,
            conditions,
            repeats,
            budget,
            counted: program.may_loop(),
            blocks: vec![None; graph.steps.len()],
            done: vec![false; graph.steps.len()],
            awaited: graph.into.clone(),
            landing: Vec::new(),
            graph,
            checks: Vec::new(),
            give_back,
            mask: None,
            careful,
            nan,
            unchecked: Vec::new(),
            negated: Vec::new(),
            reciprocals: Vec::new(),
            covered: Vec::new(),
            numbers: Vec::new(),
            uniforms: Uniforms::default(),
            indexed: Vec::new(),
            lanes: Vec::new(),
        };
        compiler.builder.seal_block(start);
        compiler.onward(0);
        compiler.check_budget();
        for at in 0..compiler.graph.order.len() {
            let state = compiler.graph.order[at];
            if compiler.done[state] {
                continue;
            }
            let block = compiler.block(state);
            compiler.builder.switch_to_block(block);
            compiler.emit(state);
            compiler.check_budget();
        }
        compiler.builder.switch_to_block(give_back);
        let returned = compiler.builder.ins().iconst(types::I32, PARTED);
        compiler.builder.ins().return_(&[returned]);
        Some(compiler.uniforms)
    }

    fn leave_block(&mut self) {
        self.check_where_made();
        self.negated.clear();
        self.reciprocals.clear();
        self.numbers.clear();
        self.covered.clear();
        self.indexed.clear();
        self.lanes.clear();
    }

    fn check_where_made(&mut self) {
        let mut unchecked = std::mem::take(&mut self.unchecked);
        let Some(block) = self.builder.current_block().filter(|_| !unchecked.is_empty()) else { return };
        let mut nan = self.builder.use_var(self.nan);
        let func = &mut *self.builder.func;
        let made = |func: &Function, value: Value| func.dfg.value_def(value).inst().filter(|&inst| func.layout.inst_block(inst) == Some(block));
        unchecked.sort_by(|&a, &b| match (made(func, a), made(func, b)) {
            (Some(a), Some(b)) => func.layout.pp_cmp(a, b),
            (a, b) => a.is_none().cmp(&b.is_none()),
        });
        let together = if cfg!(target_arch = "aarch64") { 1 } else { 2 };
        for checked in unchecked.chunks(together) {
            let last = checked[checked.len() - 1];
            let at = [made(func, last), made(func, nan)];
            let mut cursor = FuncCursor::new(func);
            match at {
                [Some(value), Some(nan)] if cursor.func.layout.pp_cmp(value, nan).is_lt() => cursor.goto_after_inst(nan),
                [Some(value), _] => cursor.goto_after_inst(value),
                [None, _] => cursor.goto_bottom(block),
            }
            nan = if together == 1 {
                cursor.ins().fmax(nan, last)
            } else {
                let nans = cursor.ins().fcmp(FloatCC::Unordered, checked[0], last);
                let nans = cursor.ins().bitcast(types::F32X4, MemFlagsData::new(), nans);
                cursor.ins().bor(nan, nans)
            };
        }
        self.builder.def_var(self.nan, nan);
    }

    fn unnegated(&self, value: Value) -> Value {
        self.negated.iter().find(|(negated, _)| *negated == value).map_or(value, |&(_, of)| of)
    }

    fn absorb(&mut self, value: Value) {
        let of = self.unnegated(value);
        self.unchecked.retain(|&unchecked| unchecked != of && unchecked != value);
        self.covered.push(of);
    }

    fn reciprocal_of(&self, value: Value) -> Option<Value> {
        self.reciprocals.iter().find(|(reciprocal, _)| *reciprocal == value).map(|&(_, of)| of)
    }

    fn check_once(&mut self, value: Value) {
        let of = self.unnegated(value);
        if self.unchecked.contains(&of) || self.covered.contains(&of) {
            return;
        }
        self.check(of);
        if let Some(source) = self.reciprocal_of(of) {
            self.absorb(source);
        }
    }

    fn spend(&mut self) {
        if self.counted {
            let budget = self.builder.use_var(self.budget);
            let spent = self.builder.ins().iadd_imm_s(budget, -1);
            self.builder.def_var(self.budget, spent);
        }
    }

    fn check_budget(&mut self) {
        while let Some((check, state)) = self.checks.pop() {
            self.builder.seal_block(check);
            self.builder.switch_to_block(check);
            let budget = self.builder.use_var(self.budget);
            let low = self.builder.ins().icmp_imm_s(IntCC::SignedLessThan, budget, MOST_STATES as i64);
            let target = self.block(state);
            self.landing.push(state);
            self.builder.ins().brif(low, self.give_back, &[], target, &[]);
            self.landed();
        }
    }

    fn block(&mut self, state: usize) -> Block {
        *self.blocks[state].get_or_insert_with(|| self.builder.create_block())
    }

    fn to(&mut self, state: usize) -> Block {
        if self.counted && self.done[state] {
            let check = self.builder.create_block();
            self.checks.push((check, state));
            return check;
        }
        self.landing.push(state);
        self.block(state)
    }

    fn landed(&mut self) {
        while let Some(state) = self.landing.pop() {
            self.awaited[state] -= 1;
            if self.awaited[state] == 0 {
                let block = self.block(state);
                self.builder.seal_block(block);
            }
        }
    }

    fn inline(&self, state: usize) -> bool {
        self.graph.into[state] == 1 && !self.graph.branched[state]
    }

    fn onward(&mut self, state: usize) {
        if self.inline(state) {
            self.emit(state);
            return;
        }
        let target = self.to(state);
        self.builder.ins().jump(target, &[]);
        self.landed();
    }

    fn emit(&mut self, mut state: usize) {
        loop {
            self.done[state] = true;
            if !matches!(self.graph.steps[state], Step::Run { .. } | Step::Leave(_)) {
                self.leave_block();
            }
            let next = match self.graph.steps[state] {
                Step::Finish => {
                    self.finish();
                    return;
                }
                Step::Leave(next) => next,
                Step::Iterate { integer, level, again, done } => {
                    let at = offset_of!(Context, ints) as u32 + integer * 4 + 2;
                    let increment = self.builder.ins().sload8(types::I32, constant(), self.context, at as i32);
                    let counter = self.builder.use_var(self.loop_counter);
                    let stepped = self.builder.ins().iadd(counter, increment);
                    self.builder.def_var(self.loop_counter, stepped);
                    let repeats = self.builder.use_var(self.repeats[level]);
                    let more = self.builder.create_block();
                    let done = self.to(done);
                    self.builder.ins().brif(repeats, more, &[], done, &[]);
                    self.landed();
                    self.builder.seal_block(more);
                    self.builder.switch_to_block(more);
                    let fewer = self.builder.ins().iadd_imm_s(repeats, -1);
                    self.builder.def_var(self.repeats[level], fewer);
                    again
                }
                Step::Run { pc, depth, next } => {
                    self.spend();
                    self.instruction(pc, depth);
                    next
                }
                Step::Uniform { pc, taken, other } => {
                    self.spend();
                    self.uniform(pc, taken, other);
                    return;
                }
                Step::Conditional { pc, taken, other, parted } => {
                    self.spend();
                    match self.conditional(pc, taken, other, parted) {
                        Some(next) => next,
                        None => return,
                    }
                }
            };
            if !self.inline(next) {
                self.leave_block();
                let target = self.to(next);
                self.builder.ins().jump(target, &[]);
                self.landed();
                return;
            }
            state = next;
        }
    }

    fn instruction(&mut self, pc: u32, depth: usize) {
        let op = self.program.ops[pc as usize];
        let instruction = op.instruction;
        match op.opcode {
            OpCode::SetEmit => {
                let slot = self.builder.ins().iconst(types::I32, instruction.emit_vertex().min(2) as i64);
                let completes = self.builder.ins().iconst(types::I32, instruction.emit_primitive() as i64);
                self.builder.ins().call(self.helpers.set_emit, &[self.context, slot, completes]);
            }
            OpCode::Emit => {
                self.store_outputs();
                self.builder.ins().call(self.helpers.emit, &[self.context]);
            }
            OpCode::Loop => {
                let integer = instruction.integer_index() & 3;
                let at = offset_of!(Context, ints) as u32 + integer * 4;
                let repeats = self.builder.ins().uload8(types::I32, constant(), self.context, at as i32);
                let first = self.builder.ins().uload8(types::I32, constant(), self.context, (at + 1) as i32);
                self.builder.def_var(self.loop_counter, first);
                self.builder.def_var(self.repeats[depth], repeats);
            }
            OpCode::Nop | OpCode::Call | OpCode::Break => {}
            _ => self.arithmetic(&op),
        }
    }

    fn uniform(&mut self, pc: u32, taken: usize, other: usize) {
        let op = self.program.ops[pc as usize];
        let instruction = op.instruction;
        let bools = self.builder.ins().load(types::I32, constant(), self.context, offset_of!(Context, bools) as i32);
        let set = self.builder.ins().band_imm_u(bools, 1i64 << instruction.bool_index());
        let inverted = op.opcode == OpCode::JmpU && instruction.flow_target().1 & 1 != 0;
        let (taken, other) = (self.to(taken), self.to(other));
        if inverted {
            self.builder.ins().brif(set, other, &[], taken, &[]);
        } else {
            self.builder.ins().brif(set, taken, &[], other, &[]);
        }
        self.landed();
    }

    fn conditional(&mut self, pc: u32, taken: usize, other: usize, parted: Option<(Parted, usize)>) -> Option<usize> {
        let lanes = self.condition(self.program.ops[pc as usize].instruction);
        let all = self.builder.ins().vall_true(lanes);
        let none_check = self.builder.create_block();
        let taken = self.to(taken);
        self.builder.ins().brif(all, taken, &[], none_check, &[]);
        self.landed();
        self.builder.seal_block(none_check);
        self.builder.switch_to_block(none_check);
        let any = self.builder.ins().vany_true(lanes);
        let other = self.to(other);
        let Some((parted, next)) = parted else {
            self.builder.ins().brif(any, self.give_back, &[], other, &[]);
            self.landed();
            return None;
        };
        let both = self.builder.create_block();
        self.builder.ins().brif(any, both, &[], other, &[]);
        self.landed();
        self.builder.seal_block(both);
        self.builder.switch_to_block(both);
        let rest = self.builder.ins().bnot(lanes);
        match parted {
            Parted::Bodies([first, second]) => {
                self.predicated(first, lanes, Vec::new());
                self.predicated(second, rest, Vec::new());
            }
            Parted::Ahead { lands, end } => self.predicated((pc + 1, end), rest, vec![(lands, lanes)]),
        }
        Some(next)
    }

    fn predicated(&mut self, (start, end): (u32, u32), mask: Value, mut lands: Vec<(u32, Value)>) {
        let mut flowing = mask;
        let mut pc = start;
        while pc < end {
            for at in (0..lands.len()).rev() {
                if lands[at].0 == pc {
                    let (_, landed) = lands.swap_remove(at);
                    flowing = self.builder.ins().bor(flowing, landed);
                }
            }
            let op = self.program.ops[pc as usize];
            self.spend();
            let (destination, count) = op.instruction.flow_target();
            match op.opcode {
                OpCode::IfC | OpCode::IfU => {
                    let lanes = match op.opcode {
                        OpCode::IfC => self.condition(op.instruction),
                        _ => self.uniform_lanes(op.instruction.bool_index(), false),
                    };
                    let (then, otherwise, next) = if_ranges(pc, destination, count);
                    let taken = self.builder.ins().band(flowing, lanes);
                    let others = self.builder.ins().band_not(flowing, lanes);
                    self.predicated(then, taken, Vec::new());
                    self.predicated(otherwise, others, Vec::new());
                    pc = next;
                }
                OpCode::JmpC | OpCode::JmpU => {
                    let lanes = match op.opcode {
                        OpCode::JmpC => self.condition(op.instruction),
                        _ => self.uniform_lanes(op.instruction.bool_index(), count & 1 != 0),
                    };
                    let jumping = self.builder.ins().band(flowing, lanes);
                    lands.push((destination, jumping));
                    flowing = self.builder.ins().band_not(flowing, lanes);
                    pc += 1;
                }
                _ => {
                    let outer = self.mask.replace(flowing);
                    self.arithmetic(&op);
                    self.mask = outer;
                    pc += 1;
                }
            }
        }
    }

    fn uniform_lanes(&mut self, index: u32, inverted: bool) -> Value {
        let bools = self.builder.ins().load(types::I32, constant(), self.context, offset_of!(Context, bools) as i32);
        let set = self.builder.ins().band_imm_u(bools, 1i64 << index);
        let test = if inverted { IntCC::Equal } else { IntCC::NotEqual };
        let set = self.builder.ins().icmp_imm_u(test, set, 0);
        let set = self.builder.ins().bmask(types::I32, set);
        self.builder.ins().splat(types::I32X4, set)
    }

    fn assign(&mut self, variable: Variable, value: Value) {
        let value = match self.mask {
            Some(mask) => {
                let old = self.builder.use_var(variable);
                let floats = self.builder.func.dfg.value_type(value) == types::F32X4;
                let mask = if floats { self.floats(mask) } else { mask };
                self.builder.ins().bitselect(mask, value, old)
            }
            None => value,
        };
        self.builder.def_var(variable, value);
    }

    fn condition(&mut self, instruction: super::isa::Instruction) -> Value {
        let reference = instruction.condition_reference();
        let [x, y] = [0, 1].map(|component| {
            let condition = self.builder.use_var(self.conditions[component]);
            if reference[component] { condition } else { self.builder.ins().bnot(condition) }
        });
        match instruction.condition_op() {
            0 => self.builder.ins().bor(x, y),
            1 => self.builder.ins().band(x, y),
            2 => x,
            _ => y,
        }
    }

    fn store_outputs(&mut self) {
        for register in registers(self.program.outputs) {
            for component in 0..4 {
                let value = self.builder.use_var(self.outputs[register][component]);
                let at = offset_of!(Context, outputs) + (register * 4 + component) * 16;
                self.builder.ins().store(MemFlagsData::trusted(), value, self.context, at as i32);
            }
        }
    }

    fn finish(&mut self) {
        self.store_outputs();
        let gave = if self.careful {
            self.builder.ins().iconst(types::I32, 0)
        } else {
            let nan = self.builder.use_var(self.nan);
            let number = self.builder.ins().fcmp(FloatCC::Equal, nan, nan);
            let numbers = self.builder.ins().vall_true(number);
            let [fine, nan] = [0, NAN].map(|gave| self.builder.ins().iconst(types::I32, gave));
            self.builder.ins().select(numbers, fine, nan)
        };
        self.builder.ins().return_(&[gave]);
    }

    fn splat(&mut self, value: f32) -> Value {
        let scalar = self.builder.ins().f32const(value);
        self.builder.ins().splat(types::F32X4, scalar)
    }

    fn floats(&mut self, mask: Value) -> Value {
        self.builder.ins().bitcast(types::F32X4, MemFlagsData::new(), mask)
    }

    fn uniform_at(&mut self, pointer: Value) -> [Value; 4] {
        std::array::from_fn(|component| {
            let scalar = self.builder.ins().load(types::F32, constant(), pointer, (component * 4) as i32);
            self.builder.ins().splat(types::F32X4, scalar)
        })
    }

    fn uniform_pointer(&mut self, index: Value) -> Value {
        self.uniforms.indexed = true;
        let index = self.builder.ins().umin(index, self.outside);
        let wide = self.builder.ins().uextend(types::I64, index);
        let offset = self.builder.ins().ishl_imm_u(wide, 4);
        self.builder.ins().iadd(self.table, offset)
    }

    fn source(&mut self, operand: &Operand, needed: u8) -> [Value; 4] {
        let flags = constant();
        let register = operand.register as usize;
        let read = (0..4).filter(|component| needed & (1 << component) != 0).fold(0u8, |read, component| read | 1 << operand.swizzle[component]);
        let load = |compiler: &mut Self, rows: usize| -> [Value; 4] {
            std::array::from_fn(|component| match read & (1 << component) {
                0 => compiler.splat(0.0),
                _ => compiler.builder.ins().load(types::F32X4, flags, compiler.context, (rows + component * 16) as i32),
            })
        };
        let value: [Value; 4] = match register {
            0x00..=0x0F => load(self, offset_of!(Context, inputs) + register * 64),
            0x10..=0x1F => std::array::from_fn(|component| self.builder.use_var(self.temps[register - 0x10][component])),
            _ => {
                let base = register as i64 - 0x20;
                match operand.index {
                    0 => {
                        self.uniforms.direct |= 1 << base;
                        load(self, offset_of!(Context, rows) + base as usize * 64)
                    }
                    3 => {
                        let counter = self.builder.use_var(self.loop_counter);
                        let index = self.builder.ins().iadd_imm_s(counter, base);
                        let pointer = self.uniform_pointer(index);
                        self.uniform_at(pointer)
                    }
                    index => {
                        let offsets = self.builder.use_var(self.address[index as usize - 1]);
                        self.uniforms_apart(offsets, base)
                    }
                }
            }
        };
        let value = operand.swizzle.map(|component| value[component as usize]);
        if !operand.negate {
            return value;
        }
        value.map(|row| {
            let negated = self.builder.ins().fneg(row);
            self.negated.push((negated, row));
            if let Some(of) = self.reciprocal_of(row) {
                self.reciprocals.push((negated, of));
            }
            negated
        })
    }

    fn uniforms_apart(&mut self, offsets: Value, base: i64) -> [Value; 4] {
        if let Some((_, rows)) = self.indexed.iter().find(|(key, _)| *key == (offsets, base)) {
            return *rows;
        }
        let lanes = match self.lanes.iter().find(|(of, _)| *of == offsets) {
            Some((_, lanes)) => *lanes,
            None => {
                let lanes = std::array::from_fn(|lane| self.builder.ins().extractlane(offsets, lane as u8));
                self.lanes.push((offsets, lanes));
                lanes
            }
        };
        let [a, b, c, d] = lanes.map(|offset| {
            let index = self.builder.ins().iadd_imm_s(offset, base);
            let pointer = self.uniform_pointer(index);
            self.builder.ins().load(types::I8X16, constant(), pointer, 0)
        });
        const LOW_WORDS: [u8; 4] = [0, 4, 1, 5];
        const HIGH_WORDS: [u8; 4] = [2, 6, 3, 7];
        const LOW_HALVES: [u8; 4] = [0, 1, 4, 5];
        const HIGH_HALVES: [u8; 4] = [2, 3, 6, 7];
        let (ab, cd) = (self.words(a, b, LOW_WORDS), self.words(c, d, LOW_WORDS));
        let (ab_high, cd_high) = (self.words(a, b, HIGH_WORDS), self.words(c, d, HIGH_WORDS));
        let rows = [
            self.words(ab, cd, LOW_HALVES),
            self.words(ab, cd, HIGH_HALVES),
            self.words(ab_high, cd_high, LOW_HALVES),
            self.words(ab_high, cd_high, HIGH_HALVES),
        ];
        let little = MemFlagsData::new().with_endianness(cranelift_codegen::ir::Endianness::Little);
        let rows = rows.map(|row| self.builder.ins().bitcast(types::F32X4, little, row));
        self.indexed.push(((offsets, base), rows));
        rows
    }

    fn words(&mut self, a: Value, b: Value, picked: [u8; 4]) -> Value {
        let bytes: Vec<u8> = picked.iter().flat_map(|word| (0..4).map(move |byte| word * 4 + byte)).collect();
        let picked = self.builder.func.dfg.immediates.push(bytes.into());
        self.builder.ins().shuffle(a, b, picked)
    }

    fn write(&mut self, op: &Op, value: [Value; 4]) {
        let register = op.destination as usize;
        let row = match register {
            0x00..=0x0F => self.outputs[register],
            0x10..=0x1F => self.temps[register - 0x10],
            _ => return,
        };
        for (component, variable) in row.into_iter().enumerate() {
            if op.mask & (0b1000 >> component) != 0 {
                self.assign(variable, value[component]);
            }
        }
    }

    fn multiply(&mut self, a: Value, b: Value) -> Value {
        let product = self.builder.ins().fmul(a, b);
        if !self.careful {
            if self.reciprocal_of(a).or(self.reciprocal_of(b)).is_none() {
                self.absorb(a);
                self.absorb(b);
                return product;
            }
            self.check_once(a);
            self.check_once(b);
            let number = self.builder.ins().fcmp(FloatCC::Equal, product, product);
            let number = self.floats(number);
            let zeroed = self.builder.ins().band(product, number);
            self.numbers.push(zeroed);
            return zeroed;
        }
        let [product_number, a_number, b_number] = [product, a, b].map(|value| self.builder.ins().fcmp(FloatCC::Equal, value, value));
        let numbers = self.builder.ins().band(a_number, b_number);
        let zeroed = self.builder.ins().band_not(numbers, product_number);
        let zeroed = self.floats(zeroed);
        self.builder.ins().band_not(product, zeroed)
    }

    fn check(&mut self, value: Value) -> Value {
        if !self.careful && !self.numbers.contains(&value) {
            self.unchecked.push(value);
        }
        value
    }

    fn dot(&mut self, a: &[Value; 4], b: &[Value; 4], count: usize, w: bool) -> Value {
        let start = std::iter::empty::<f32>().sum::<f32>();
        let mut sum = self.multiply(a[0], b[0]);
        if start.to_bits() != (-0.0f32).to_bits() {
            let start = self.splat(start);
            sum = self.builder.ins().fadd(start, sum);
        }
        for component in 1..count {
            let product = self.multiply(a[component], b[component]);
            sum = self.builder.ins().fadd(sum, product);
        }
        if w {
            sum = self.builder.ins().fadd(sum, b[3]);
        }
        self.check(sum)
    }

    fn helped(&mut self, helper: FuncRef, value: Value) -> Value {
        let at = offset_of!(Context, scratch) as i32;
        self.builder.ins().store(MemFlagsData::trusted(), value, self.context, at);
        self.builder.ins().call(helper, &[self.context]);
        self.builder.ins().load(types::F32X4, MemFlagsData::trusted(), self.context, at)
    }

    fn greater(&mut self, x: Value, y: Value) -> Value {
        let greater = self.builder.ins().fcmp(FloatCC::GreaterThan, x, y);
        let greater = self.floats(greater);
        self.builder.ins().bitselect(greater, x, y)
    }

    fn lesser(&mut self, x: Value, y: Value) -> Value {
        let less = self.builder.ins().fcmp(FloatCC::LessThan, x, y);
        let less = self.floats(less);
        self.builder.ins().bitselect(less, x, y)
    }

    fn ones(&mut self, mask: Value) -> Value {
        let one = self.splat(1.0);
        let one = self.builder.ins().bitcast(types::I32X4, MemFlagsData::new(), one);
        let picked = self.builder.ins().band(mask, one);
        self.floats(picked)
    }

    fn each_apart(&mut self, components: u8, values: &[[Value; 4]; 3], mut f: impl FnMut(&mut Self, [Value; 3]) -> Value) -> [Value; 4] {
        let mut result = values[0];
        for component in registers(components as u16) {
            let from = values.map(|value| value[component]);
            let before = registers(components as u16).take_while(|&before| before < component).find(|&before| values.map(|value| value[before]) == from);
            result[component] = match before {
                Some(before) => result[before],
                None => f(self, from),
            };
        }
        result
    }

    fn arithmetic(&mut self, op: &Op) {
        if !op.opcode.writes() && !matches!(op.opcode, OpCode::Mova | OpCode::Cmp) {
            return;
        }
        let written = |component: usize| op.mask & (0b1000 >> component) != 0;
        let each = (0..4).filter(|&component| written(component)).fold(0u8, |each, component| each | 1 << component);
        let needed = match op.opcode {
            OpCode::Mad | OpCode::MadI => [each; 3],
            OpCode::Dp3 => [0b0111, 0b0111, 0],
            OpCode::Dp4 => [0b1111, 0b1111, 0],
            OpCode::Dph | OpCode::DphI => [0b0111, 0b1111, 0],
            OpCode::Rcp | OpCode::Rsq | OpCode::Ex2 | OpCode::Lg2 => [0b0001, 0, 0],
            OpCode::Dst | OpCode::DstI => [0b0110, 0b1010, 0],
            OpCode::LitP => [0b1011, 0, 0],
            OpCode::Mova => [0b0011, 0, 0],
            OpCode::Cmp => [0b0011, 0b0011, 0],
            OpCode::Flr => [0b1111, 0, 0],
            OpCode::Mov => [each, 0, 0],
            _ => [each, each, 0],
        };
        let mut values = [[self.splat(0.0); 4]; 3];
        for ((value, operand), needed) in values.iter_mut().zip(&op.sources).zip(needed) {
            if needed != 0 {
                *value = self.source(operand, needed);
            }
        }
        let [a, b, _] = values;
        let pairs = |compiler: &mut Self, f: fn(&mut Self, Value, Value) -> Value| compiler.each_apart(each, &values, |compiler, [x, y, _]| f(compiler, x, y));
        let result: [Value; 4] = match op.opcode {
            OpCode::Add => pairs(self, |c, x, y| c.builder.ins().fadd(x, y)),
            OpCode::Mul => pairs(self, |c, x, y| {
                let product = c.multiply(x, y);
                c.check(product)
            }),
            OpCode::Mad | OpCode::MadI => self.each_apart(each, &values, |compiler, [x, y, z]| {
                let product = compiler.multiply(x, y);
                compiler.absorb(z);
                let sum = compiler.builder.ins().fadd(product, z);
                compiler.check(sum)
            }),
            OpCode::Max => pairs(self, Self::greater),
            OpCode::Min => pairs(self, Self::lesser),
            OpCode::Dp3 => [self.dot(&a, &b, 3, false); 4],
            OpCode::Dp4 => [self.dot(&a, &b, 4, false); 4],
            OpCode::Dph | OpCode::DphI => [self.dot(&a, &b, 3, true); 4],
            OpCode::Mov => a,
            OpCode::Flr => a.map(|row| self.builder.ins().floor(row)),
            OpCode::Rcp => {
                let one = self.splat(1.0);
                let result = self.builder.ins().fdiv(one, a[0]);
                self.reciprocals.push((result, a[0]));
                [result; 4]
            }
            OpCode::Rsq => {
                let one = self.splat(1.0);
                let root = self.builder.ins().sqrt(a[0]);
                let result = self.builder.ins().fdiv(one, root);
                self.reciprocals.push((result, a[0]));
                [result; 4]
            }
            OpCode::Ex2 => [self.helped(self.helpers.exp2, a[0]); 4],
            OpCode::Lg2 => [self.helped(self.helpers.log2, a[0]); 4],
            OpCode::Sge | OpCode::SgeI => pairs(self, |c, x, y| {
                let mask = c.builder.ins().fcmp(FloatCC::GreaterThanOrEqual, x, y);
                c.ones(mask)
            }),
            OpCode::Slt | OpCode::SltI => pairs(self, |c, x, y| {
                let mask = c.builder.ins().fcmp(FloatCC::LessThan, x, y);
                c.ones(mask)
            }),
            OpCode::Dst | OpCode::DstI => {
                let one = self.splat(1.0);
                let product = self.multiply(a[1], b[1]);
                self.check(product);
                [one, product, a[2], b[3]]
            }
            OpCode::LitP => {
                let zero = self.splat(0.0);
                let x = self.builder.ins().fcmp(FloatCC::GreaterThanOrEqual, a[0], zero);
                let w = self.builder.ins().fcmp(FloatCC::GreaterThanOrEqual, a[3], zero);
                self.assign(self.conditions[0], x);
                self.assign(self.conditions[1], w);
                let (low, high) = (self.splat(-127.9961), self.splat(127.9961));
                let raised = self.greater(low, a[1]);
                let clamped = self.lesser(high, raised);
                [self.greater(a[0], zero), clamped, zero, self.greater(a[3], zero)]
            }
            OpCode::Mova => {
                if op.mask & 0b1000 != 0 {
                    let x = self.builder.ins().fcvt_to_sint_sat(types::I32X4, a[0]);
                    self.assign(self.address[0], x);
                }
                if op.mask & 0b0100 != 0 {
                    let y = self.builder.ins().fcvt_to_sint_sat(types::I32X4, a[1]);
                    self.assign(self.address[1], y);
                }
                return;
            }
            OpCode::Cmp => {
                let modes = op.instruction.compare_modes();
                for component in 0..2 {
                    let condition = match modes[component] {
                        0 => Some(FloatCC::Equal),
                        1 => Some(FloatCC::NotEqual),
                        2 => Some(FloatCC::LessThan),
                        3 => Some(FloatCC::LessThanOrEqual),
                        4 => Some(FloatCC::GreaterThan),
                        5 => Some(FloatCC::GreaterThanOrEqual),
                        _ => None,
                    };
                    let mask = match condition {
                        Some(condition) => self.builder.ins().fcmp(condition, a[component], b[component]),
                        None => {
                            let all = self.builder.ins().iconst(types::I32, -1);
                            self.builder.ins().splat(types::I32X4, all)
                        }
                    };
                    self.assign(self.conditions[component], mask);
                }
                return;
            }
            _ => return,
        };
        self.write(op, result);
    }
}

const DEEPEST_PARTED: usize = 8;

impl Program {
    fn may_loop(&self) -> bool {
        self.ops.iter().zip(0u32..).any(|(op, pc)| {
            let (destination, count) = op.instruction.flow_target();
            match op.opcode {
                OpCode::Loop | OpCode::Break | OpCode::BreakC => true,
                OpCode::JmpC | OpCode::JmpU => destination <= pc,
                OpCode::IfC | OpCode::IfU => destination + count <= pc,
                _ => false,
            }
        })
    }

    fn maskable(&self, (start, end): (u32, u32), depth: usize, lands: &[u32]) -> bool {
        if depth > DEEPEST_PARTED || start > end || end as usize > PROGRAM_SIZE {
            return false;
        }
        let mut level = Vec::new();
        let mut landing = lands.to_vec();
        let mut pc = start;
        while pc < end {
            level.push(pc);
            let op = &self.ops[pc as usize];
            let (destination, count) = op.instruction.flow_target();
            match op.opcode {
                OpCode::IfC | OpCode::IfU => {
                    let (then, otherwise, next) = if_ranges(pc, destination, count);
                    if next <= pc || next > end || !self.maskable(then, depth + 1, &[]) || !self.maskable(otherwise, depth + 1, &[]) {
                        return false;
                    }
                    pc = next;
                }
                OpCode::JmpC | OpCode::JmpU if pc < destination && destination <= end => {
                    landing.push(destination);
                    pc += 1;
                }
                OpCode::Call
                | OpCode::CallC
                | OpCode::CallU
                | OpCode::JmpC
                | OpCode::JmpU
                | OpCode::Loop
                | OpCode::Break
                | OpCode::BreakC
                | OpCode::End
                | OpCode::Emit
                | OpCode::SetEmit => return false,
                _ => pc += 1,
            }
        }
        landing.iter().all(|&at| at == end || level.binary_search(&at).is_ok())
    }

    fn ahead(&self, pc: u32, destination: u32) -> Option<u32> {
        let mut end = destination;
        let mut at = pc + 1;
        while at < end && (at as usize) < PROGRAM_SIZE {
            let op = &self.ops[at as usize];
            let (target, count) = op.instruction.flow_target();
            match op.opcode {
                OpCode::JmpC | OpCode::JmpU if target > at => end = end.max(target),
                OpCode::IfC | OpCode::IfU => {
                    let (_, _, next) = if_ranges(at, target, count);
                    if next > at {
                        end = end.max(next);
                        at = next;
                        continue;
                    }
                }
                _ => {}
            }
            at += 1;
        }
        self.maskable((pc + 1, end), 0, &[destination]).then_some(end)
    }
}

fn branch(op: &Op, pc: u32, taken: bool, frames: &[Frame]) -> State {
    let (destination, count) = op.instruction.flow_target();
    let mut frames = frames.to_vec();
    let mut enter = |start: u32, count: u32, return_address: u32| {
        frames.push(Frame { end: start + count, return_address, start, integer: None });
        start
    };
    let next = match op.opcode {
        OpCode::Call | OpCode::CallU | OpCode::CallC if taken => enter(destination, count, pc + 1),
        OpCode::JmpC | OpCode::JmpU if taken => destination,
        OpCode::IfC | OpCode::IfU if taken => enter(pc + 1, destination - (pc + 1).min(destination), destination + count),
        OpCode::IfC | OpCode::IfU => enter(destination, count, destination + count),
        OpCode::Break | OpCode::BreakC if taken => {
            let mut next = pc + 1;
            while let Some(frame) = frames.pop() {
                if frame.integer.is_some() {
                    next = frame.return_address;
                    break;
                }
            }
            next
        }
        _ => pc + 1,
    };
    (next, frames)
}

#[derive(Clone, Debug, PartialEq)]
struct Saved {
    key: (u64, u32),
    program: Vec<u32>,
    descriptors: Vec<u32>,
}

impl Saved {
    fn of(unit: &ShaderUnit, key: (u64, u32)) -> Saved {
        let trimmed = |words: &[u32]| words[..words.iter().rposition(|&word| word != 0).map_or(0, |last| last + 1)].to_vec();
        Saved { key, program: trimmed(&unit.program[..]), descriptors: trimmed(&unit.descriptors[..]) }
    }

    fn size(&self) -> usize {
        20 + 4 * (self.program.len() + self.descriptors.len())
    }
}

const MAGIC: &[u8; 4] = b"ZKVP";
const VERSION: u32 = 1;
const MAX_SAVED: usize = 4096;
const MAX_FILE: usize = 16 << 20;

fn encode(entries: &[Saved]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&VERSION.to_le_bytes());
    bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for entry in entries {
        bytes.extend_from_slice(&entry.key.0.to_le_bytes());
        bytes.extend_from_slice(&entry.key.1.to_le_bytes());
        bytes.extend_from_slice(&(entry.program.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(entry.descriptors.len() as u32).to_le_bytes());
        for word in entry.program.iter().chain(&entry.descriptors) {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    }
    bytes
}

fn decode(bytes: &[u8]) -> Vec<Saved> {
    fn word(bytes: &[u8]) -> u32 {
        u32::from_le_bytes(bytes.try_into().unwrap())
    }
    let mut at = 0usize;
    let mut take = |count: usize| -> Option<&[u8]> {
        let found = bytes.get(at..at.checked_add(count)?)?;
        at += count;
        Some(found)
    };
    let mut found = Vec::new();
    let _ = (|| -> Option<()> {
        if take(4)? != MAGIC || word(take(4)?) != VERSION {
            return None;
        }
        let count = word(take(4)?) as usize;
        for _ in 0..count.min(MAX_SAVED) {
            let fingerprint = u64::from_le_bytes(take(8)?.try_into().unwrap());
            let entry = word(take(4)?);
            let (program, descriptors) = (word(take(4)?) as usize, word(take(4)?) as usize);
            if program > PROGRAM_SIZE || descriptors > super::DESCRIPTOR_SIZE {
                return None;
            }
            let words = take(4 * (program + descriptors))?.chunks_exact(4).map(word).collect::<Vec<u32>>();
            let (program, descriptors) = words.split_at(program);
            if Program::from_saved(program, descriptors).fingerprint == fingerprint {
                found.push(Saved { key: (fingerprint, entry), program: program.to_vec(), descriptors: descriptors.to_vec() });
            }
        }
        Some(())
    })();
    found
}

#[derive(Default)]
struct Memory {
    path: Option<std::path::PathBuf>,
    entries: Vec<Saved>,
    bytes: usize,
    dirty: bool,
}

fn memory() -> std::sync::MutexGuard<'static, Memory> {
    static MEMORY: OnceLock<Mutex<Memory>> = OnceLock::new();
    MEMORY.get_or_init(|| Mutex::new(Memory::default())).lock().unwrap_or_else(|e| e.into_inner())
}

fn saving() -> bool {
    memory().path.is_some()
}

fn record_saved(saved: Saved) {
    let mut memory = memory();
    if memory.path.is_none()
        || memory.entries.len() >= MAX_SAVED
        || memory.bytes + saved.size() > MAX_FILE
        || memory.entries.iter().any(|kept| kept.key == saved.key)
    {
        return;
    }
    memory.bytes += saved.size();
    memory.entries.push(saved);
    memory.dirty = true;
}

fn save_if_dirty() {
    let (path, bytes) = {
        let mut memory = memory();
        let Some(path) = memory.path.clone().filter(|_| memory.dirty) else { return };
        memory.dirty = false;
        (path, encode(&memory.entries))
    };
    let temporary = path.with_extension("tmp");
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&temporary, &bytes))
        .and_then(|()| std::fs::rename(&temporary, &path));
    if let Err(error) = written {
        log::warn!("could not save the shader programs to {}, {error}", path.display());
    }
}

static WARM_START: Mutex<Option<std::time::Instant>> = Mutex::new(None);

fn warmed_one() {
    if finish_one(&crate::WARM_LEFT[0]) == 0 {
        if let Some(started) = WARM_START.lock().unwrap_or_else(|e| e.into_inner()).take() {
            log::info!("warmed up the shader programs in {:?}", started.elapsed());
        }
    }
}

fn finish_one(left: &AtomicUsize) -> usize {
    left.fetch_sub(1, Ordering::Relaxed) - 1
}

fn exchange_reading_for_jobs(left: &AtomicUsize, jobs: usize) -> usize {
    left.fetch_add(jobs, Ordering::Relaxed);
    finish_one(left)
}

const MOST_SCANNED: usize = 256;

fn warm_key(saved: &Saved, shares: bool) -> SlotKey {
    if !shares {
        return saved.key;
    }
    slot_key(&Program::from_saved(&saved.program, &saved.descriptors), saved.key.1, shares)
}

fn scanned_to_warm(dir: &std::path::Path) -> Vec<(SlotKey, Saved)> {
    super::ahead::scanned_programs(dir)
        .into_iter()
        .map(|super::ahead::ScannedProgram { code, descriptors, entry }| {
            let program = Program::from_saved(&code, &descriptors);
            (slot_key(&program, entry, true), Saved { key: (program.fingerprint, entry), program: code, descriptors })
        })
        .collect()
}

fn warm_jobs(slots: &mut HashMap<SlotKey, Slot>, most_slots: usize, wanted: Vec<(SlotKey, Saved)>) -> Vec<Job> {
    let mut jobs = Vec::new();
    for (key, saved) in wanted {
        if slots.len() >= most_slots {
            break;
        }
        if slots.contains_key(&key) {
            continue;
        }
        slots.insert(key, Slot::Compiling);
        jobs.push(Job { source: Source::Saved(saved), key, record: None, warm: true, tier: Tier::Full, quick: None });
    }
    jobs
}

pub(crate) fn start_title(path: Option<std::path::PathBuf>) {
    let on = crate::backend::renderer_options().is_none_or(|options| options.warm_vertex_programs);
    let path = path.filter(|_| on && enabled());
    *memory() = Memory { path: path.clone(), ..Memory::default() };
    let Some(path) = path else { return };
    crate::WARM_LEFT[0].fetch_add(1, Ordering::Relaxed);
    crate::WARM_QUEUED[0].store(0, Ordering::Relaxed);
    static SAVER: OnceLock<()> = OnceLock::new();
    SAVER.get_or_init(|| {
        let spawned = std::thread::Builder::new().name("shader programs".to_owned()).spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(10));
            save_if_dirty();
        });
        if let Err(error) = spawned {
            log::warn!("could not start saving the shader programs, {error}");
        }
    });
    let spawned = std::thread::Builder::new().name("shader warm-up".to_owned()).spawn(move || {
        queue();
        crate::threads::give_way();
        let bytes = match std::fs::metadata(&path) {
            Ok(meta) if meta.len() as usize <= MAX_FILE => std::fs::read(&path).unwrap_or_default(),
            _ => Vec::new(),
        };
        let found = decode(&bytes);
        let shares = shares_code();
        let recorded = found.iter().map(|saved| (warm_key(saved, shares), saved.clone())).collect();
        let scanned = crate::ahead_dir().map(|dir| scanned_to_warm(&dir)).unwrap_or_default();
        let (mut jobs, scanned) = {
            let mut kept = codes();
            let recorded = warm_jobs(&mut kept, KEPT / 2, recorded);
            let most_slots = kept.len() + MOST_SCANNED;
            (recorded, warm_jobs(&mut kept, most_slots, scanned))
        };
        {
            let mut memory = memory();
            if memory.path.as_ref() == Some(&path) {
                memory.bytes = found.iter().map(Saved::size).sum();
                memory.entries = found;
            }
        }
        log::info!("queued {} shader programs of the last launch and {} of the game's files to warm up", jobs.len(), scanned.len());
        jobs.extend(scanned);
        if jobs.is_empty() {
            warmed_one();
            return;
        }
        *WARM_START.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        let left = exchange_reading_for_jobs(&crate::WARM_LEFT[0], jobs.len());
        crate::WARM_QUEUED[0].store(left, Ordering::Relaxed);
        let queue = queue();
        for job in jobs {
            queue.push(job);
        }
    });
    if let Err(error) = spawned {
        log::warn!("could not start warming up the shader programs, {error}");
        warmed_one();
    }
}

#[cfg(test)]
mod saved_tests {
    use super::*;

    fn unit() -> ShaderUnit {
        let mut unit = ShaderUnit::new();
        for (i, word) in [0x4C00_0000u32, 0x1234_5678, 0x0000_0021, 0x8800_0000].iter().enumerate() {
            unit.program[i] = *word;
        }
        unit.descriptors[0] = 0x0000_0AF1;
        unit.descriptors[3] = 0x77;
        unit.entry_point = 2;
        unit
    }

    #[test]
    fn saved_programs_round_trip_to_the_same_key() {
        let unit = unit();
        let program = Program::decode(&unit);
        let saved = Saved::of(&unit, (program.fingerprint, unit.entry_point));
        assert_eq!(saved.program.len(), 4);
        let found = decode(&encode(std::slice::from_ref(&saved)));
        assert_eq!(found, vec![saved.clone()]);
        let rebuilt = Program::from_saved(&found[0].program, &found[0].descriptors);
        assert_eq!((rebuilt.fingerprint, unit.entry_point), saved.key);
    }

    #[test]
    fn a_bad_file_gives_nothing_and_a_cut_one_what_came_before() {
        let unit = unit();
        let key = (Program::decode(&unit).fingerprint, 2);
        let good = encode(&[Saved::of(&unit, key), Saved::of(&unit, key)]);
        assert!(decode(&[]).is_empty());
        assert!(decode(b"junkjunkjunkjunkjunk").is_empty());
        assert_eq!(decode(&good[..good.len() - 3]).len(), 1);
        let mut flipped = good.clone();
        flipped[32] ^= 0xFF;
        assert_eq!(decode(&flipped).len(), 1);
        let mut huge = good.clone();
        huge[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&huge).is_empty());
        for cut in 0..good.len() {
            decode(&good[..cut]);
        }
    }

    fn moves_an_input(leftover: u32) -> ShaderUnit {
        let mut unit = ShaderUnit::new();
        unit.program[0] = 0x13 << 26;
        unit.program[1] = 0x22 << 26;
        unit.program[9] = leftover;
        unit.descriptors[0] = 0x0000_036F;
        unit.descriptors[100] = leftover;
        unit
    }

    fn to_warm(units: &[ShaderUnit], shares: bool) -> Vec<(SlotKey, Saved)> {
        let saved = units.iter().map(|unit| Saved::of(unit, (Program::decode(unit).fingerprint, 0)));
        saved.map(|saved| (warm_key(&saved, shares), saved)).collect()
    }

    #[test]
    fn saved_programs_that_run_the_same_code_warm_once_when_shared() {
        let mut other = moves_an_input(0);
        other.program[0] |= 1 << 21;
        let units = [moves_an_input(0), moves_an_input(5), moves_an_input(6), other];
        assert_eq!(warm_jobs(&mut HashMap::new(), KEPT, to_warm(&units, true)).len(), 2);
        assert_eq!(warm_jobs(&mut HashMap::new(), KEPT, to_warm(&units, false)).len(), 4);
        assert_eq!(warm_jobs(&mut HashMap::new(), 1, to_warm(&units, true)).len(), 1);
    }

    #[test]
    fn a_scanned_program_is_found_by_a_draw_with_leftovers_and_not_queued_twice() {
        let folder = super::super::ahead::ScanFolder::new("found-by-a-draw");
        folder.write("index.tsv", b"0\t2\tv0-1,g1-1\t/a\n");
        folder.write("0.bin", &[0x13u32 << 26, 0x22 << 26, 0x0000_036F].map(u32::to_le_bytes).concat());
        let mut slots = HashMap::new();
        let recorded = warm_jobs(&mut slots, KEPT, to_warm(&[moves_an_input(3)], true));
        let scanned = warm_jobs(&mut slots, KEPT, scanned_to_warm(&folder.0));
        assert_eq!((recorded.len(), scanned.len()), (1, 1));
        let drawn = Program::decode(&moves_an_input(77));
        for entry in [0, 1] {
            assert!(slots.contains_key(&slot_key(&drawn, entry, true)));
            assert!(!slots.contains_key(&slot_key(&drawn, entry, false)));
        }
    }

    #[test]
    fn without_sharing_a_scanned_program_is_compiled_before_a_draw_asks_for_it() {
        const CHILD: &str = "ZAKURO_SCAN_WARM_TEST";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let name = thread.name().expect("test name");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains(name), "{output:?}");
            return;
        }

        let folder = super::super::ahead::ScanFolder::new("warmed-unshared");
        folder.write("index.tsv", b"0\t2\tv0-1\t/a\n");
        folder.write("0.bin", &[0x13u32 << 26, 0x22 << 26, 0x0000_036F].map(u32::to_le_bytes).concat());
        assert!(!shares_code());
        crate::set_ahead_dir(Some(folder.0.clone()));
        start_title(Some(folder.0.join("title.bin")));
        let started = std::time::Instant::now();
        while crate::WARM_LEFT[0].load(Ordering::Relaxed) != 0 {
            assert!(started.elapsed().as_secs() < 60, "programs were never warmed");
            std::thread::yield_now();
        }
        let unit = moves_an_input(77);
        let drawn = Arc::new(Program::decode(&unit));
        let before = crate::PROGRAMS_COMPILED.load(Ordering::Relaxed);
        assert!(compiled(&unit, &drawn).is_some());
        assert_eq!(crate::PROGRAMS_COMPILED.load(Ordering::Relaxed), before, "the draw compiled it again");
    }

    #[test]
    fn a_restart_during_warming_keeps_the_true_number_left() {
        let left = AtomicUsize::new(1);
        assert_eq!(exchange_reading_for_jobs(&left, 3), 3);
        assert_eq!(finish_one(&left), 2);
        left.fetch_add(1, Ordering::Relaxed);
        assert_eq!(finish_one(&left), 2);
        assert_eq!(exchange_reading_for_jobs(&left, 4), 5);
        let counted_down: Vec<usize> = (0..5).map(|_| finish_one(&left)).collect();
        assert_eq!(counted_down, [4, 3, 2, 1, 0]);
        left.fetch_add(1, Ordering::Relaxed);
        assert_eq!(exchange_reading_for_jobs(&left, 0), 0);
    }

    #[test]
    fn a_restart_during_warming_ends_with_nothing_left_to_warm() {
        const CHILD: &str = "ZAKURO_WARM_RESTART_TEST";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let name = thread.name().expect("test name");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains(name), "{output:?}");
            return;
        }

        const PROGRAMS: u32 = 300;
        let saved: Vec<Saved> = (0..PROGRAMS)
            .map(|n| {
                let unit = moves_an_input(0x00AB_0000 + n);
                Saved::of(&unit, (Program::decode(&unit).fingerprint, 0))
            })
            .collect();
        let folder = super::super::ahead::ScanFolder::new("restart");
        folder.write("title.bin", &encode(&saved));
        let left = || crate::WARM_LEFT[0].load(Ordering::Relaxed);
        let started = std::time::Instant::now();
        let wait_until = |done: &dyn Fn(usize) -> bool| {
            while !done(left()) {
                assert!(left() <= 2 * PROGRAMS as usize + 2, "{} left", left());
                assert!(started.elapsed().as_secs() < 60, "{} left", left());
                std::thread::yield_now();
            }
        };
        let paused = queue().jobs.lock().unwrap();
        start_title(Some(folder.0.join("title.bin")));
        wait_until(&|left| left > 1);
        start_title(Some(folder.0.join("title.bin")));
        drop(paused);
        wait_until(&|left| left == 0);
        let all_warmed = || saved.iter().all(|saved| matches!(codes().get(&saved.key), Some(Slot::Done(_))));
        while !all_warmed() {
            assert!(started.elapsed().as_secs() < 60, "programs were never warmed");
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(left(), 0);
        start_title(None);
    }

    #[test]
    fn both_workers_warm_before_play_and_one_after() {
        assert_eq!([0, 1].map(|worker| takes_warm_jobs(worker, false)), [true, true]);
        assert_eq!([0, 1].map(|worker| takes_warm_jobs(worker, true)), [true, false]);
    }

    #[test]
    fn a_queued_program_a_draw_asks_for_is_compiled_first() {
        let queue = Queue::new();
        let mut unit = ShaderUnit::new();
        unit.program[0] = 0x22 << 26;
        let program = Arc::new(Program::decode(&unit));
        let job = |fingerprint, warm| Job {
            source: Source::Ready(program.clone()),
            key: (fingerprint, 0),
            record: None,
            warm,
            tier: if warm { Tier::Full } else { Tier::Quick },
            quick: None,
        };
        queue.push(job(1, true));
        queue.push(job(2, true));
        queue.push(job(3, false));
        queue.promote((2, 0));
        queue.promote((9, 0));
        let first = queue.take(|| false);
        assert_eq!((first.key.0, first.warm, first.tier), (2, true, Tier::Quick));
        let order: Vec<u64> = (0..2).map(|_| queue.take(|| true).key.0).collect();
        assert_eq!(order, [3, 1]);
    }

    #[test]
    fn the_games_programs_are_taken_before_full_and_warm_ones() {
        let queue = Queue::new();
        let mut unit = ShaderUnit::new();
        unit.program[0] = 0x22 << 26;
        let program = Arc::new(Program::decode(&unit));
        let quick = Arc::new(compile(&program, 0, Tier::Quick).expect("compiled"));
        let job = |fingerprint, warm, full: bool| Job {
            source: Source::Ready(program.clone()),
            key: (fingerprint, 0),
            record: None,
            warm,
            tier: if full || warm { Tier::Full } else { Tier::Quick },
            quick: full.then(|| quick.clone()),
        };
        queue.push(job(1, true, false));
        queue.push(job(2, false, true));
        queue.push(job(3, false, false));
        queue.push(job(4, true, false));
        queue.push(job(5, false, false));
        let order: Vec<u64> = (0..5).map(|_| queue.take(|| true).key.0).collect();
        assert_eq!(order, [3, 5, 2, 1, 4]);
        queue.push(job(6, true, false));
        queue.push(job(7, false, true));
        queue.push(job(8, false, false));
        assert_eq!(queue.take(|| false).key.0, 8);
        assert_eq!(queue.take(|| true).key.0, 7);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_quick_code_is_compiled_again_in_full() {
        let mut unit = ShaderUnit::new();
        unit.program[0] = (0x13 << 26) | (0x05 << 21) | ((0x20 + 77) << 12);
        unit.program[1] = 0x22 << 26;
        unit.prepare();
        let program = unit.decoded.clone().expect("prepared");
        let key = (program.fingerprint, unit.entry_point);
        let quick = Arc::new(compile(&program, unit.entry_point, Tier::Quick).expect("compiled"));
        quick.runs.store(HOT, Ordering::Relaxed);
        codes().insert(key, Slot::Done(Some(quick.clone())));
        let found = compiled(&unit, &program).expect("the quick code");
        assert!(Arc::ptr_eq(&found, &quick));
        let start = std::time::Instant::now();
        while !matches!(codes().get(&key), Some(Slot::Done(Some(current))) if current.tier == Tier::Full) {
            assert!(start.elapsed().as_secs() < 60, "never compiled in full");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
