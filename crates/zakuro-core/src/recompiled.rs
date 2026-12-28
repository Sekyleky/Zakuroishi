use std::cell::Cell;
use std::ffi::c_void;
use std::path::Path;

use recomp_abi::{Code, Context, Host, EXIT_BUDGET, EXIT_SVC, EXIT_UNWIND, NOTHING_HELD, TRAIL};
use zakuro_common::memory_map::PAGE_MASK;
use zakuro_cpu::{Bus, Cpu, Exit};

use crate::kernel::object::ObjectId;
use crate::memory::Memory;
use crate::System;

pub use recomp_abi::Linked;

pub fn installed(program_id: u64) -> Option<std::path::PathBuf> {
    recomp_abi::installed(program_id)
}

pub fn outdated(path: &Path) -> bool {
    !recomp_abi::Library::open(path).is_ok_and(|code| code.generation() >= recomp_abi::GENERATION)
}

pub struct Library {
    code: recomp_abi::Library,
    mods: Option<Box<ModCode>>,
    fallbacks: Cell<u64>,
    in_place: Cell<u64>,
    tick_at: Cell<u32>,
    wait_at: Cell<u32>,
    release_at: Cell<u32>,
    found: Box<[Found]>,
    pub(crate) qa: Option<Box<crate::interp_qa::Counter>>,
}

struct ModCode {
    code: recomp_abi::Library,
    watched: Vec<(u32, Box<[u8]>)>,
}

impl ModCode {
    fn checked(code: recomp_abi::Library, memory: &Memory) -> Option<Self> {
        let pieces = code.origins(0)?.pieces();
        if pieces.is_empty() || code.abi() != recomp_abi::ABI || !code.modules().is_empty() {
            return None;
        }
        let watched = Self::snapshot(pieces, memory)?;
        Some(Self { code, watched })
    }

    fn snapshot(pieces: &[recomp_abi::Piece], memory: &Memory) -> Option<Vec<(u32, Box<[u8]>)>> {
        let mut watched = Vec::new();
        for piece in pieces {
            let mut hash = recomp_abi::CodeHash::default();
            let mut at = piece.start;
            while at < piece.end {
                let page = memory.page_read(at)?;
                let offset = (at & PAGE_MASK) as usize;
                let count = (page.len() - offset).min((piece.end - at) as usize);
                let bytes = &page[offset..offset + count];
                hash.add(bytes);
                watched.push((at, Box::from(bytes)));
                at += count as u32;
            }
            if hash.value() != piece.hash {
                return None;
            }
        }
        Some(watched)
    }

    fn unchanged(&self, memory: &Memory) -> bool {
        self.watched.iter().all(|(at, expected)| {
            let offset = (at & PAGE_MASK) as usize;
            memory.page_read(*at).is_some_and(|page| &page[offset..offset + expected.len()] == expected.as_ref())
        })
    }
}

impl System {
    pub fn load_native_mods(&mut self, path: &Path) -> bool {
        let Some(library) = &mut self.recompiled else { return true };
        let code = match recomp_abi::Library::open(path) {
            Ok(code) => code,
            Err(_) => {
                let why = if path.is_file() { "the file cannot be opened" } else { "none has been built" };
                log::warn!("native mod code: not loaded, {why}");
                return false;
            }
        };
        let Some(mods) = ModCode::checked(code, &self.memory) else {
            log::warn!("native mod code: not loaded, built for another mod selection or game version");
            return false;
        };
        log::info!("native mod code: {}", mods.code.describe());
        library.found = Library::nothing_found();
        library.mods = Some(Box::new(mods));
        true
    }
}

type Found = Cell<(u32, Option<Code>)>;

const FOUND: usize = 65536;

fn slot(address: u32) -> usize {
    ((address >> 2) ^ (address >> 18) ^ ((address & 3) << 14)) as usize & (FOUND - 1)
}

pub enum Stop {
    Svc(u32),
    Exit(Exit),
    Left,
    Declined,
}

struct Machine<'a> {
    system: *mut System,
    library: &'a Library,
    pending: Option<Exit>,
    cycles: u64,
    budget: i32,
    ran: u64,
    deadline: Option<u64>,
    event: Option<u64>,
    limit: u64,
    left: bool,
    went_on: bool,
    due: Option<u64>,
    held: Option<(ObjectId, u64)>,
    lends: bool,
    tick_wanted: bool,
}

impl Machine<'_> {
    #[inline(always)]
    unsafe fn caught_up(&mut self, ctx: &mut Context) {
        if ctx.done != 0 || ctx.ticks != 0 {
            unsafe { self.catch_up(ctx) };
        }
    }

    unsafe fn catch_up(&mut self, ctx: &mut Context) {
        let done = std::mem::take(&mut ctx.done);
        let ticks = std::mem::take(&mut ctx.ticks);
        let cost = ctx.tick_cost as u64;
        let last_tick = done == 0 || ctx.trail[(done - 1) as usize % TRAIL] == ctx.tick_at;
        let after = ctx.tick_last + if last_tick { cost } else { 0 };
        let budget = ctx.tick_end.saturating_sub(after).min(i32::MAX as u64) as i32;
        self.ran += (self.budget.saturating_sub(budget).max(0) as u64).saturating_sub(cost.saturating_mul(ticks as u64));
        self.cycles = after;
        self.budget = budget;
        self.went_on = true;
        self.library.in_place.set(self.library.in_place.get() + done.max(ticks) as u64);
        let system = unsafe { &mut *self.system };
        if let Some((object, _)) = self.held {
            system.kernel.held_as(object, ctx.holding);
        }
        match done {
            0 => system.ticks_in_place(ctx.tick_at, ticks, ctx.tick_last),
            _ => system.answered_in_place(&ctx.trail, done, ctx.tick_last, after),
        }
    }

    #[inline(always)]
    fn take_back(&mut self, ctx: &mut Context) {
        self.held = None;
        ctx.held_floor = NOTHING_HELD;
    }

    unsafe fn lend(&mut self, ctx: &mut Context, (mutex, wait): (u32, bool), at: u32) {
        let system = unsafe { &*self.system };
        let Some(due) = self.due else { return };
        let handle = match wait {
            true => match system.memory.plain_read32(mutex) {
                Some(handle) => handle,
                None => return,
            },
            false => mutex,
        };
        let Some((object, holding, until)) = system.kernel.lendable(handle, system.cpu.cycles) else { return };
        self.held = Some((object, due.min(until)));
        ctx.held = handle;
        ctx.holding = holding;
        let (site, kept) = if wait { (&mut ctx.wait_at, &self.library.wait_at) } else { (&mut ctx.release_at, &self.library.release_at) };
        *site = at;
        kept.set(at);
        self.held_from(ctx);
    }

    fn held_from(&self, ctx: &mut Context) {
        ctx.held_floor = self.held.map_or(NOTHING_HELD, |(_, due)| {
            let floor = ctx.tick_end as i64 - due as i64;
            floor.clamp(i32::MIN as i64, i32::MAX as i64) as i32
        });
    }

    fn ticks_from(&self, ctx: &mut Context) {
        ctx.tick_end = self.cycles + self.budget.max(0) as u64;
        ctx.tick_floor = self.due.map_or(i32::MAX, |due| {
            let floor = ctx.tick_end as i64 + ctx.tick_cost as i64 - due as i64;
            floor.clamp(i32::MIN as i64, i32::MAX as i64) as i32
        });
        self.held_from(ctx);
    }
}

unsafe fn machine<'a>(ctx: *mut Context) -> &'a mut Machine<'a> {
    unsafe { &mut *((*ctx).user as *mut Machine) }
}

unsafe fn memory<'a>(ctx: *mut Context) -> &'a mut Memory {
    unsafe { &mut (*machine(ctx).system).memory }
}

unsafe extern "C" fn read8(ctx: *mut Context, address: u32) -> u8 {
    unsafe { memory(ctx).read8(address) }
}

unsafe extern "C" fn read16(ctx: *mut Context, address: u32) -> u16 {
    unsafe { memory(ctx).read16(address) }
}

unsafe extern "C" fn read32(ctx: *mut Context, address: u32) -> u32 {
    unsafe { memory(ctx).read32(address) }
}

unsafe extern "C" fn write8(ctx: *mut Context, address: u32, value: u8) {
    unsafe { memory(ctx).write8(address, value) }
}

unsafe extern "C" fn write16(ctx: *mut Context, address: u32, value: u16) {
    unsafe { memory(ctx).write16(address, value) }
}

unsafe extern "C" fn write32(ctx: *mut Context, address: u32, value: u32) {
    unsafe { memory(ctx).write32(address, value) }
}

unsafe extern "C" fn interpret(ctx: *mut Context, address: u32, _opcode: u32) {
    unsafe {
        let machine = machine(ctx);
        machine.library.fallbacks.set(machine.library.fallbacks.get() + 1);
        let ctx = &mut *ctx;
        machine.caught_up(ctx);
        machine.take_back(ctx);
        let system = &mut *machine.system;
        load(ctx, &mut system.cpu);
        system.cpu.regs[15] = address;
        let exit = system.cpu.step(&mut system.memory);
        store(&system.cpu, ctx);
        let step = if ctx.thumb != 0 { 2 } else { 4 };
        if exit.is_some() || ctx.r[15] != address.wrapping_add(step) {
            machine.pending = exit;
            ctx.exit = EXIT_UNWIND;
        }
    }
}

unsafe extern "C" fn lookup(ctx: *mut Context, address: u32) -> Option<Code> {
    unsafe { machine(ctx).library.lookup(address) }
}

pub(crate) fn svcs_in_place() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("ZAKURO_SVC_IN_PLACE").map_or(true, |value| value != "0"))
}

unsafe extern "C" fn svc(ctx: *mut Context, number: u32) {
    unsafe {
        let machine = machine(ctx);
        let ctx = &mut *ctx;
        machine.caught_up(ctx);
        let lent = machine.held.is_some();
        machine.take_back(ctx);
        if !svcs_in_place() || !crate::kernel::svc::in_place(number) {
            ctx.svc = number;
            ctx.exit = EXIT_SVC;
            return;
        }
        let system = &mut *machine.system;
        let ran = machine.budget.saturating_sub(ctx.budget).max(0) as u64;
        machine.ran += ran;
        let cycles = machine.cycles + ran;
        let at = ctx.r[15] | ctx.thumb as u32;
        let (event, deadline, limit, library) = (machine.event, machine.deadline, machine.limit, machine.library);
        let preempt = system.next_preempt;
        let mut tick_at = None;
        let mut mutex = None;
        let done = match number {
            0x28 => {
                let mut cycles = cycles;
                if let Some(period) = system.spin.due(cycles).then(|| system.spin_period(at)).flatten() {
                    let core = Core::of(ctx, &system.cpu);
                    if let Some(skipped) = system.spin_skip(&core, cycles, at, period, event, deadline, library) {
                        machine.ran += skipped.instructions;
                        library.in_place.set(library.in_place.get() + skipped.svcs);
                        cycles += skipped.cycles;
                    }
                }
                system.tick_in_place(cycles, at, event, deadline, limit, library).inspect(|_| {
                    ctx.r[0] = cycles as u32;
                    ctx.r[1] = (cycles >> 32) as u32;
                    tick_at = Some(at);
                })
            }
            0x25 => {
                let regs = [ctx.r[0], ctx.r[1], ctx.r[2], ctx.r[3], ctx.r[4]];
                system.wait_in_place(cycles, at, regs, event, deadline, limit, library).map(|(budget, index)| {
                    ctx.r[0] = 0;
                    ctx.r[1] = index;
                    mutex = (regs[2] == 1).then_some((regs[1], true));
                    budget
                })
            }
            0x14 => {
                let handle = ctx.r[0];
                system.release_in_place(cycles, at, handle, event, deadline, limit, library).inspect(|_| {
                    ctx.r[0] = 0;
                    mutex = Some((handle, false));
                })
            }
            _ => None,
        };
        if let Some(budget) = done {
            machine.cycles = system.cpu.cycles;
            ctx.budget = budget.min(i32::MAX as u64) as i32;
            machine.went_on = true;
            library.in_place.set(library.in_place.get() + 1);
            machine.budget = ctx.budget;
            let passed = system.next_preempt != preempt;
            if passed {
                machine.due = system.tick_due(event, deadline);
            }
            let wanted = number == 0x28 && std::mem::take(&mut machine.tick_wanted);
            if passed || wanted || machine.cycles + machine.budget as u64 != ctx.tick_end {
                machine.ticks_from(ctx);
            }
            if let Some(at) = tick_at {
                ctx.tick_at = at;
                library.tick_at.set(at);
            }
            if let Some(mutex) = mutex.filter(|_| machine.lends) {
                machine.lend(ctx, mutex, at);
            } else if lent && tick_at.is_some() {
                let (handle, release_at) = (ctx.held, ctx.release_at);
                machine.lend(ctx, (handle, false), release_at);
            }
            let wants = match number {
                0x28 => system.spin.wants_tick(),
                _ => system.spin.due(machine.cycles) && system.history_repeats(),
            };
            if wants {
                ctx.tick_floor = i32::MAX;
                machine.tick_wanted = true;
            }
            return;
        }
        load(ctx, &mut system.cpu);
        system.cpu.cycles = machine.cycles + ran;
        let next = system.svc_in_place(number, machine.event, machine.deadline, machine.library);
        store(&system.cpu, ctx);
        machine.cycles = system.cpu.cycles;
        match next {
            Some((budget, event, limit)) => {
                ctx.budget = budget.min(i32::MAX as u64) as i32;
                machine.event = event;
                machine.limit = limit;
                machine.went_on = true;
                machine.library.in_place.set(machine.library.in_place.get() + 1);
                machine.budget = ctx.budget;
                machine.due = (*machine.system).tick_due(event, machine.deadline);
                machine.ticks_from(ctx);
            }
            None => {
                machine.event = None;
                machine.left = true;
                ctx.exit = EXIT_UNWIND;
            }
        }
        machine.budget = ctx.budget;
    }
}

static HOST: Host = Host { read8, read16, read32, write8, write16, write32, interpret, lookup, svc };

fn load(ctx: &Context, cpu: &mut Cpu) {
    cpu.regs = ctx.r;
    cpu.cpsr.n = ctx.n != 0;
    cpu.cpsr.z = ctx.z != 0;
    cpu.cpsr.c = ctx.c != 0;
    cpu.cpsr.v = ctx.v != 0;
    cpu.cpsr.q = ctx.q != 0;
    cpu.cpsr.ge = ctx.ge;
    cpu.cpsr.thumb = ctx.thumb != 0;
    cpu.exclusive_addr = (ctx.exclusive != 0).then_some(ctx.exclusive_address);
}

fn store(cpu: &Cpu, ctx: &mut Context) {
    ctx.r = cpu.regs;
    ctx.n = cpu.cpsr.n as u8;
    ctx.z = cpu.cpsr.z as u8;
    ctx.c = cpu.cpsr.c as u8;
    ctx.v = cpu.cpsr.v as u8;
    ctx.q = cpu.cpsr.q as u8;
    ctx.ge = cpu.cpsr.ge;
    ctx.thumb = cpu.cpsr.thumb as u8;
    ctx.exclusive = cpu.exclusive_addr.is_some() as u8;
    ctx.exclusive_address = cpu.exclusive_addr.unwrap_or(0);
    ctx.tls = cpu.cp15.thread_id_ro;
}

impl Library {
    pub fn open(path: &Path) -> Result<Library, String> {
        let library = recomp_abi::Library::open(path).map(Library::new)?;
        if zakuro_fs::READ_AHEAD.load(std::sync::atomic::Ordering::Relaxed) {
            let path = path.to_path_buf();
            let _ = std::thread::Builder::new().name("code-read-ahead".into()).spawn(move || {
                let _ = std::fs::File::open(path).and_then(|mut file| std::io::copy(&mut file, &mut std::io::sink()));
            });
        }
        Ok(library)
    }

    pub fn linked(linked: &Linked) -> Result<Library, String> {
        recomp_abi::Library::linked(linked).map(Library::new)
    }

    fn new(mut code: recomp_abi::Library) -> Library {
        if std::env::var("ZAKURO_NATIVES").is_ok_and(|value| value == "0") && code.set_natives(false) {
            log::info!("the library's natives are off, the title's own code runs for them");
        }
        Library {
            code,
            mods: None,
            fallbacks: Cell::new(0),
            in_place: Cell::new(0),
            tick_at: Cell::new(recomp_abi::NO_TICKS),
            wait_at: Cell::new(recomp_abi::NO_TICKS),
            release_at: Cell::new(recomp_abi::NO_TICKS),
            found: Library::nothing_found(),
            qa: option_env!("ZAKURO_QA_TRACE").map(|_| Box::default()),
        }
    }

    fn nothing_found() -> Box<[Found]> {
        (0..FOUND).map(|_| Cell::new((u32::MAX, None))).collect()
    }

    pub fn outdated(&self) -> bool {
        self.code.generation() < recomp_abi::GENERATION
    }

    pub fn checks_itself(&self) -> bool {
        self.code.origins(0).is_some()
    }

    pub fn fallbacks(&self) -> u64 {
        self.fallbacks.get()
    }

    pub fn in_place(&self) -> u64 {
        self.in_place.get()
    }

    pub fn describe(&self) -> String {
        self.code.describe()
    }

    fn lookup(&self, address: u32) -> Option<Code> {
        let slot = &self.found[slot(address)];
        match slot.get() {
            (seen, code) if seen == address => code,
            _ => {
                let code = self.mods.as_ref().and_then(|mods| mods.code.lookup(address)).or_else(|| self.code.lookup(address));
                slot.set((address, code));
                code
            }
        }
    }

    pub fn has_code(&self, address: u32) -> bool {
        self.lookup(address).is_some()
    }

    pub(crate) fn guard_mods(&mut self, memory: &Memory) {
        if self.mods.as_ref().is_some_and(|mods| !mods.unchanged(memory)) {
            self.found = Library::nothing_found();
            self.mods = None;
            log::warn!("mod instructions changed, disabling native mod code");
        }
    }

    pub fn check(&mut self, memory: &mut Memory) -> usize {
        let stale = self.code.check(0, 0, |address, bytes| memory.read_bytes(address, bytes));
        self.found = Library::nothing_found();
        if let (Some(qa), Some(origins)) = (&mut self.qa, self.code.origins(0)) {
            let read = |address, bytes: &mut [u8]| memory.read_bytes(address, bytes);
            qa.set_stale(crate::interp_qa::stale(origins.pieces(), origins.functions(), origins.runs(), read));
        }
        stale
    }

    pub fn place(&mut self, name: &str, base: u32, memory: &mut Memory) {
        let Some(index) = self.code.module_index(name) else { return };
        self.code.place(index, base);
        self.found = Library::nothing_found();
        if base == 0 {
            return;
        }
        let started = std::time::Instant::now();
        let stale = self.code.check(index + 1, base, |address, bytes| memory.read_bytes(address, bytes));
        log::info!("recompiled code for {name} runs at 0x{base:08X}, checked in {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
        if stale > 0 {
            log::warn!("{stale} functions of {name} changed since it was recompiled, they run in the interpreter");
        }
    }

    pub fn run(&self, system: &mut System, budget: u64, deadline: Option<u64>, event: Option<u64>, limit: u64) -> (u64, Stop, Option<u64>) {
        let system: *mut System = system;
        let budget = budget.min(i32::MAX as u64) as i32;
        let (cycles, read_pages, write_pages, vfp, fpscr) = unsafe {
            let (read_pages, write_pages) = (*system).memory.page_tables();
            let vfp = &raw mut (*system).cpu.vfp.regs as *mut u32;
            let fpscr = &raw mut (*system).cpu.vfp.fpscr;
            ((*system).cpu.cycles, read_pages, write_pages, vfp, fpscr)
        };
        let mut ctx = Context {
            r: [0; 16],
            n: 0,
            z: 0,
            c: 0,
            v: 0,
            q: 0,
            thumb: 0,
            ge: 0,
            exclusive: 0,
            budget,
            exit: 0,
            svc: 0,
            depth: 0,
            exclusive_address: 0,
            tls: 0,
            read_pages,
            write_pages,
            vfp,
            fpscr,
            host: &HOST,
            user: std::ptr::null_mut(),
            stack_limit: 0,
            tick_end: 0,
            tick_last: 0,
            tick_floor: i32::MAX,
            tick_cost: crate::kernel::svc::SYSTEM_TICK_COST as i32,
            tick_at: recomp_abi::NO_TICKS,
            ticks: 0,
            wait_at: recomp_abi::NO_TICKS,
            release_at: recomp_abi::NO_TICKS,
            held: 0,
            holding: 0,
            held_floor: NOTHING_HELD,
            done: 0,
            trail: [0; TRAIL],
        };
        store(unsafe { &(*system).cpu }, &mut ctx);
        let runs = |at: u32| at != recomp_abi::NO_TICKS && unsafe { (*system).memory.is_executable(at & !1) } && self.has_code(at);
        for (site, kept) in [(&mut ctx.tick_at, &self.tick_at), (&mut ctx.wait_at, &self.wait_at), (&mut ctx.release_at, &self.release_at)] {
            if runs(kept.get()) {
                *site = kept.get();
            }
        }
        let due = unsafe { (*system).tick_due(event, deadline) };
        let lends = self.code.abi() >= 8;
        let mut machine = Machine {
            system,
            library: self,
            pending: None,
            cycles,
            budget,
            ran: 0,
            deadline,
            event,
            limit,
            left: false,
            went_on: false,
            due,
            held: None,
            lends,
            tick_wanted: false,
        };
        ctx.user = &mut machine as *mut Machine as *mut c_void;
        machine.ticks_from(&mut ctx);

        let stop = loop {
            if ctx.budget <= 0 {
                break Stop::Left;
            }
            let Some(code) = self.lookup(ctx.r[15] | ctx.thumb as u32) else {
                break Stop::Left;
            };
            ctx.exit = 0;
            ctx.depth = 0;
            ctx.stack_limit = recomp_abi::stack_limit();
            unsafe { code(&mut ctx) };
            unsafe { machine.caught_up(&mut ctx) };
            if let Some(exit) = machine.pending.take() {
                break Stop::Exit(exit);
            }
            if machine.left {
                break Stop::Left;
            }
            match ctx.exit {
                EXIT_SVC => break Stop::Svc(ctx.svc),
                EXIT_BUDGET if machine.went_on && ctx.budget == machine.budget => break Stop::Declined,
                EXIT_BUDGET => break Stop::Left,
                _ => {}
            }
        };

        let cpu = unsafe { &mut (*system).cpu };
        load(&ctx, cpu);
        let ran = machine.budget.saturating_sub(ctx.budget.max(0)).max(0) as u64;
        cpu.cycles = machine.cycles + ran;
        (machine.ran + ran, stop, machine.event)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Core {
    pub r: [u32; 16],
    flags: [u8; 8],
    exclusive_address: u32,
    tls: u32,
    vfp: [u32; 32],
    fpscr: u32,
}

impl Core {
    pub(crate) fn of(ctx: &Context, cpu: &Cpu) -> Core {
        Core {
            r: ctx.r,
            flags: [ctx.n, ctx.z, ctx.c, ctx.v, ctx.q, ctx.thumb, ctx.ge, ctx.exclusive],
            exclusive_address: ctx.exclusive_address,
            tls: ctx.tls,
            vfp: cpu.vfp.regs,
            fpscr: cpu.vfp.fpscr,
        }
    }

    pub(crate) fn thumb(&self) -> bool {
        self.flags[5] != 0
    }
}

pub(crate) struct Sandbox {
    table: Vec<*mut u8>,
    touched: Vec<Touched>,
    used: usize,
    last: usize,
    old: Vec<Old>,
}

pub(crate) type Bytes = [u64; PAGE_SIZE / 64];

struct Touched {
    page: usize,
    at: *mut u8,
    written: Bytes,
}

struct Old {
    at: *mut u8,
    address: u32,
    old: u8,
}

const PAGE_SIZE: usize = zakuro_common::memory_map::PAGE_SIZE as usize;
const PAGE_BITS: u32 = zakuro_common::memory_map::PAGE_BITS;

impl Sandbox {
    pub(crate) fn new() -> Sandbox {
        Sandbox {
            table: vec![std::ptr::null_mut(); zakuro_common::memory_map::PAGE_TABLE_ENTRIES],
            touched: Vec::new(),
            used: 0,
            last: 0,
            old: Vec::new(),
        }
    }

    #[inline]
    fn page(&mut self, page: usize, real: *const *mut u8) -> Option<&mut Touched> {
        if self.last < self.used && self.touched[self.last].page == page {
            return Some(&mut self.touched[self.last]);
        }
        self.other_page(page, real)
    }

    fn other_page(&mut self, page: usize, real: *const *mut u8) -> Option<&mut Touched> {
        if let Some(index) = self.touched[..self.used].iter().position(|touched| touched.page == page) {
            self.last = index;
            return Some(&mut self.touched[index]);
        }
        let at = unsafe { *real.add(page) };
        if at.is_null() {
            return None;
        }
        if self.used == self.touched.len() {
            self.touched.push(Touched { page, at, written: [0; PAGE_SIZE / 64] });
        }
        let touched = &mut self.touched[self.used];
        (touched.page, touched.at) = (page, at);
        self.last = self.used;
        self.used += 1;
        Some(touched)
    }

    pub(crate) fn changed(&self, memory: &mut Memory) -> Vec<(u32, u8)> {
        let mut changed: Vec<(u32, u8)> =
            self.old.iter().filter_map(|old| Some((old.address, unsafe { *old.at })).filter(|&(_, now)| now != old.old)).collect();
        if memory.logged_any() {
            for (addr, old) in memory.logged_old() {
                let mut now = [0u8];
                memory.read_bytes(addr, &mut now);
                if now[0] != old {
                    changed.push((addr, now[0]));
                }
            }
        }
        changed.sort_unstable();
        changed.dedup();
        changed
    }

    pub(crate) fn written(&mut self, memory: &Memory) -> Vec<(u32, Bytes)> {
        self.touched[..self.used].sort_unstable_by_key(|touched| touched.page);
        self.last = 0;
        let mut written: Vec<(u32, Bytes)> = self.touched[..self.used].iter().map(|touched| (touched.page as u32, touched.written)).collect();
        if memory.logged_any() {
            for (addr, _) in memory.logged_old() {
                let page = addr >> PAGE_BITS;
                let index = match written.binary_search_by_key(&page, |&(page, _)| page) {
                    Ok(index) => index,
                    Err(index) => {
                        written.insert(index, (page, [0; PAGE_SIZE / 64]));
                        index
                    }
                };
                let offset = (addr as usize) % PAGE_SIZE;
                written[index].1[offset / 64] |= 1 << (offset % 64);
            }
        }
        written
    }

    pub(crate) fn put_back(&mut self, memory: &mut Memory) {
        memory.undo_writes();
        for old in self.old.drain(..) {
            unsafe { *old.at = old.old };
        }
        for touched in &mut self.touched[..self.used] {
            touched.written = [0; PAGE_SIZE / 64];
        }
        (self.used, self.last) = (0, 0);
    }
}

pub(crate) struct Side {
    pub svcs: Vec<(u32, u64, u32)>,
    pub cost: u64,
    pub end: Core,
}

struct Run<'a> {
    system: *mut System,
    library: &'a Library,
    sandbox: *mut Sandbox,
    start: (u32, u8, u32, u32),
    period: usize,
    tick: u64,
    from: i32,
    svcs: Vec<(u32, u64, u32)>,
    mutex: Option<u32>,
    holding: u32,
    end: Option<(u64, Core)>,
    failed: bool,
    vfp: [u32; 32],
    fpscr: u32,
}

unsafe fn run<'a>(ctx: *mut Context) -> &'a mut Run<'a> {
    unsafe { &mut *((*ctx).user as *mut Run) }
}

impl Run<'_> {
    #[inline]
    fn write(&mut self, address: u32, value: u32, len: usize) {
        let (system, sandbox) = unsafe { (&mut *self.system, &mut *self.sandbox) };
        let offset = address as usize % PAGE_SIZE;
        if offset % 64 + len > 64 {
            return self.write_bytes(address, value, len);
        }
        let (_, real) = system.memory.page_tables();
        let Some(touched) = sandbox.page((address >> PAGE_BITS) as usize, real) else {
            self.failed = true;
            return;
        };
        let at = touched.at;
        let (word, mask) = (offset / 64, ((1u64 << len) - 1) << (offset % 64));
        let mut fresh = mask & !touched.written[word];
        if fresh != 0 {
            touched.written[word] |= mask;
            let logged = system.memory.logged_any();
            while fresh != 0 {
                let byte = word * 64 + fresh.trailing_zeros() as usize;
                fresh &= fresh - 1;
                let address = (address & !(PAGE_SIZE as u32 - 1)) | byte as u32;
                let old = unsafe { *at.add(byte) };
                let old = if logged { system.memory.logged_old_at(address).unwrap_or(old) } else { old };
                sandbox.old.push(Old { at: unsafe { at.add(byte) }, address, old });
            }
        }
        unsafe { std::ptr::copy_nonoverlapping(value.to_le_bytes().as_ptr(), at.add(offset), len) };
    }

    #[cold]
    fn write_bytes(&mut self, address: u32, value: u32, len: usize) {
        for (offset, &byte) in value.to_le_bytes()[..len].iter().enumerate() {
            self.write(address.wrapping_add(offset as u32), byte as u32, 1);
        }
    }

    fn core(&self, ctx: &Context) -> Core {
        Core {
            r: ctx.r,
            flags: [ctx.n, ctx.z, ctx.c, ctx.v, ctx.q, ctx.thumb, ctx.ge, ctx.exclusive],
            exclusive_address: ctx.exclusive_address,
            tls: ctx.tls,
            vfp: self.vfp,
            fpscr: self.fpscr,
        }
    }
}

unsafe extern "C" fn side_read8(ctx: *mut Context, address: u32) -> u8 {
    unsafe { (*run(ctx).system).memory.read8(address) }
}

unsafe extern "C" fn side_read16(ctx: *mut Context, address: u32) -> u16 {
    unsafe { (*run(ctx).system).memory.read16(address) }
}

unsafe extern "C" fn side_read32(ctx: *mut Context, address: u32) -> u32 {
    unsafe { (*run(ctx).system).memory.read32(address) }
}

unsafe extern "C" fn side_write8(ctx: *mut Context, address: u32, value: u8) {
    unsafe { run(ctx).write(address, value as u32, 1) }
}

unsafe extern "C" fn side_write16(ctx: *mut Context, address: u32, value: u16) {
    unsafe { run(ctx).write(address, value as u32, 2) }
}

unsafe extern "C" fn side_write32(ctx: *mut Context, address: u32, value: u32) {
    unsafe { run(ctx).write(address, value, 4) }
}

struct SideBus<'a>(&'a mut Memory);

impl Bus for SideBus<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.0.read8(addr)
    }

    fn read16(&mut self, addr: u32) -> u16 {
        self.0.read16(addr)
    }

    fn read32(&mut self, addr: u32) -> u32 {
        self.0.read32(addr)
    }

    fn write8(&mut self, addr: u32, value: u8) {
        self.0.write8(addr, value)
    }

    fn write16(&mut self, addr: u32, value: u16) {
        self.0.write16(addr, value)
    }

    fn write32(&mut self, addr: u32, value: u32) {
        self.0.write32(addr, value)
    }
}

unsafe extern "C" fn side_interpret(ctx: *mut Context, address: u32, _opcode: u32) {
    unsafe {
        let run = run(ctx);
        let ctx = &mut *ctx;
        let system = &mut *run.system;
        let mut cpu = system.cpu.clone();
        load(ctx, &mut cpu);
        (cpu.vfp.regs, cpu.vfp.fpscr) = (run.vfp, run.fpscr);
        cpu.regs[15] = address;
        let exit = cpu.step(&mut SideBus(&mut system.memory));
        store(&cpu, ctx);
        (run.vfp, run.fpscr) = (cpu.vfp.regs, cpu.vfp.fpscr);
        let step = if ctx.thumb != 0 { 2 } else { 4 };
        if exit.is_some() || ctx.r[15] != address.wrapping_add(step) {
            run.failed = true;
            ctx.exit = EXIT_UNWIND;
        }
    }
}

unsafe extern "C" fn side_lookup(ctx: *mut Context, address: u32) -> Option<Code> {
    unsafe { run(ctx).library.lookup(address) }
}

unsafe extern "C" fn side_svc(ctx: *mut Context, number: u32) {
    unsafe {
        let run = run(ctx);
        let ctx = &mut *ctx;
        let system = &mut *run.system;
        let elapsed = (run.from - ctx.budget) as u64;
        if run.svcs.len() == run.period {
            let back = number == 0x28 && (ctx.r[15], ctx.thumb, ctx.r[13], ctx.r[14]) == run.start && run.holding == 0;
            match back {
                true => run.end = Some((elapsed, run.core(ctx))),
                false => run.failed = true,
            }
            ctx.exit = EXIT_UNWIND;
            return;
        }
        run.svcs.push((ctx.r[15] | ctx.thumb as u32, elapsed, number));
        match number {
            0x28 => {
                let now = run.tick + elapsed;
                ctx.r[0] = now as u32;
                ctx.r[1] = (now >> 32) as u32;
                ctx.budget -= crate::kernel::svc::SYSTEM_TICK_COST as i32;
            }
            0x25 => match system.memory.plain_read32(ctx.r[1]) {
                Some(handle) if ctx.r[2] == 1 && *run.mutex.get_or_insert(handle) == handle && system.kernel.quiet_mutex(handle) => {
                    run.holding += 1;
                    ctx.r[0] = 0;
                    ctx.r[1] = 0;
                }
                _ => {
                    run.failed = true;
                    ctx.exit = EXIT_UNWIND;
                }
            },
            0x14 if run.mutex == Some(ctx.r[0]) && run.holding > 0 => {
                run.holding -= 1;
                ctx.r[0] = 0;
            }
            _ => {
                run.failed = true;
                ctx.exit = EXIT_UNWIND;
            }
        }
    }
}

static SIDE: Host = Host {
    read8: side_read8,
    read16: side_read16,
    read32: side_read32,
    write8: side_write8,
    write16: side_write16,
    write32: side_write32,
    interpret: side_interpret,
    lookup: side_lookup,
    svc: side_svc,
};

impl Library {
    pub(crate) unsafe fn run_on_the_side(
        &self,
        system: *mut System,
        sandbox: &mut Sandbox,
        core: &Core,
        tick: u64,
        period: usize,
        mutex: &mut Option<u32>,
    ) -> Option<Side> {
        const BUDGET: i32 = 1 << 20;
        let faulted = unsafe { (*system).memory.faulted() };
        let (read_pages, _) = unsafe { (*system).memory.page_tables() };
        let mut svcs = Vec::with_capacity(period);
        svcs.push((core.r[15] | core.thumb() as u32, 0, 0x28));
        let mut run = Run {
            system,
            library: self,
            sandbox,
            start: (core.r[15], core.flags[5], core.r[13], core.r[14]),
            period,
            tick,
            from: BUDGET,
            svcs,
            mutex: *mutex,
            holding: 0,
            end: None,
            failed: false,
            vfp: core.vfp,
            fpscr: core.fpscr,
        };
        let [n, z, c, v, q, thumb, ge, exclusive] = core.flags;
        let mut ctx = Context {
            r: core.r,
            n,
            z,
            c,
            v,
            q,
            thumb,
            ge,
            exclusive,
            budget: BUDGET - crate::kernel::svc::SYSTEM_TICK_COST as i32,
            exit: 0,
            svc: 0,
            depth: 0,
            exclusive_address: core.exclusive_address,
            tls: core.tls,
            read_pages,
            write_pages: run.sandbox_table(),
            vfp: run.vfp.as_mut_ptr(),
            fpscr: &raw mut run.fpscr,
            host: &SIDE,
            user: std::ptr::null_mut(),
            stack_limit: 0,
            tick_end: 0,
            tick_last: 0,
            tick_floor: i32::MAX,
            tick_cost: crate::kernel::svc::SYSTEM_TICK_COST as i32,
            tick_at: recomp_abi::NO_TICKS,
            ticks: 0,
            wait_at: recomp_abi::NO_TICKS,
            release_at: recomp_abi::NO_TICKS,
            held: 0,
            holding: 0,
            held_floor: NOTHING_HELD,
            done: 0,
            trail: [0; TRAIL],
        };
        ctx.r[0] = tick as u32;
        ctx.r[1] = (tick >> 32) as u32;
        ctx.user = &raw mut run as *mut c_void;
        while run.end.is_none() && !run.failed {
            let code = match self.lookup(ctx.r[15] | ctx.thumb as u32) {
                Some(code) if ctx.budget > 0 => code,
                _ => break,
            };
            ctx.exit = 0;
            ctx.depth = 0;
            ctx.stack_limit = recomp_abi::stack_limit();
            unsafe { code(&mut ctx) };
            if ctx.exit == EXIT_BUDGET {
                break;
            }
        }
        *mutex = run.mutex;
        let clean = !run.failed && unsafe { (*system).memory.faulted() } == faulted;
        let (svcs, end) = (std::mem::take(&mut run.svcs), run.end.take());
        end.filter(|_| clean).map(|(cost, end)| Side { svcs, cost, end })
    }
}

impl Run<'_> {
    fn sandbox_table(&self) -> *const *mut u8 {
        unsafe { (*self.sandbox).table.as_ptr() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_mod_code_evicts_cached_entries_even_across_pages() {
        use crate::memory::{MemoryRegion, MemoryState, Permission};
        const AT: u32 = 0x0010_0ffc;
        let mut system = System::new(crate::Config::default());
        let memory = &mut system.memory;
        let block = memory.phys.allocate(MemoryRegion::Application, 0x2000).unwrap();
        memory.map(0x0010_0000, block.addr, 0x2000, Permission::RW, MemoryState::Private);
        memory.write_bytes(AT, &[1; 8]);
        let mut hash = recomp_abi::CodeHash::default();
        hash.add(&[1; 8]);
        let pieces = [recomp_abi::Piece { start: AT, end: AT + 8, hash: hash.value() }];
        let watched = ModCode::snapshot(&pieces, memory).unwrap();
        unsafe extern "C" fn stub(_: *mut Context) -> u32 { 0 }
        static ENTRIES: [recomp_abi::Entry; 2] = [
            recomp_abi::Entry { address: AT, code: stub },
            recomp_abi::Entry { address: AT + 4, code: stub },
        ];
        let linked = |count| unsafe {
            Linked::new(0, recomp_abi::ABI, ENTRIES.as_ptr().cast(), count, std::ptr::null(), 0)
        };
        let mut library = Library::linked(&linked(1)).unwrap();
        let code = recomp_abi::Library::linked(&linked(2)).unwrap();
        library.mods = Some(Box::new(ModCode { code, watched }));
        memory.write8(AT + 8, 2);
        library.guard_mods(memory);
        assert!(library.has_code(AT + 4));
        memory.write8(AT + 7, 2);
        assert!(ModCode::snapshot(&pieces, memory).is_none());
        library.guard_mods(memory);
        assert!(!library.has_code(AT + 4));
        assert!(library.has_code(AT));
    }

    #[test]
    fn a_library_that_cant_be_opened_is_outdated() {
        assert!(outdated(Path::new("/nowhere/at/all.so")));
    }

    #[test]
    fn arm_and_thumb_code_use_every_slot() {
        let arm: std::collections::BTreeSet<usize> = (0..FOUND as u32).map(|i| slot(0x0010_0000 + 4 * i)).collect();
        let thumb: std::collections::BTreeSet<usize> = (0..FOUND as u32).map(|i| slot(0x0010_0001 + 2 * i)).collect();
        assert!(arm.len() > FOUND * 3 / 4, "{} of {FOUND}", arm.len());
        assert!(thumb.len() > FOUND * 3 / 4, "{} of {FOUND}", thumb.len());
    }
}
