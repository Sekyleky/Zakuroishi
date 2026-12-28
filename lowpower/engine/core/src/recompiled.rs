use std::cell::Cell;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{PoisonError, RwLock};

use recomp_abi::{Code, Context, Host, EXIT_BUDGET, EXIT_SVC, EXIT_UNWIND};
use zakuro_cpu::{Bus, Cpu, Exit};

use crate::kernel::svc::SYSTEM_TICK_COST;
use crate::live::Taken;
use crate::memory::Memory;
use crate::System;

pub use recomp_abi::Linked;

pub fn installed(program_id: u64) -> Option<std::path::PathBuf> {
    recomp_abi::installed(program_id)
}

pub struct Library {
    code: recomp_abi::Library,
    fallbacks: AtomicU64,
    in_place: AtomicU64,
    found: [Box<[Found]>; 3],
    placings: AtomicU64,
    seen: [AtomicU64; 3],
    taken: RwLock<Taken>,
    any_taken: AtomicBool,
}

unsafe impl Sync for Library {}
unsafe impl Send for Library {}

type Found = Cell<(u32, Option<Code>)>;

const FOUND: usize = 1 << 16;

fn slot(address: u32) -> usize {
    (address.wrapping_mul(0x9E37_79B1) >> (32 - FOUND.trailing_zeros())) as usize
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
    left: bool,
    went_on: u64,
    core: u8,
    floor: u64,
    due: u64,
    gpu_done: *const AtomicUsize,
    notes: [u32; crate::HISTORY_LENGTH],
    noted: usize,
    spin: (u64, u32),
}

unsafe fn machine<'a>(ctx: *mut Context) -> &'a mut Machine<'a> {
    unsafe { &mut *((*ctx).user as *mut Machine) }
}

unsafe fn locked<T>(ctx: *mut Context, access: impl FnOnce(&mut Memory) -> T) -> T {
    unsafe {
        let system = &mut *machine(ctx).system;
        crate::dual::acquire(system);
        let value = access(&mut system.memory);
        crate::dual::release(system);
        value
    }
}

unsafe extern "C" fn read8(ctx: *mut Context, address: u32) -> u8 {
    unsafe { locked(ctx, |memory| memory.read8(address)) }
}

unsafe extern "C" fn read16(ctx: *mut Context, address: u32) -> u16 {
    unsafe { locked(ctx, |memory| memory.read16(address)) }
}

unsafe extern "C" fn read32(ctx: *mut Context, address: u32) -> u32 {
    unsafe { locked(ctx, |memory| memory.read32(address)) }
}

unsafe extern "C" fn write8(ctx: *mut Context, address: u32, value: u8) {
    unsafe { locked(ctx, |memory| memory.write8(address, value)) }
}

unsafe extern "C" fn write16(ctx: *mut Context, address: u32, value: u16) {
    unsafe { locked(ctx, |memory| memory.write16(address, value)) }
}

unsafe extern "C" fn write32(ctx: *mut Context, address: u32, value: u32) {
    unsafe { locked(ctx, |memory| memory.write32(address, value)) }
}

fn ctx_thumb(ctx: *mut Context) -> u32 {
    unsafe { ((*ctx).thumb != 0) as u32 }
}

fn float_mode(fpscr: u32) -> u64 {
    let (old, new) = (fpcr(), (fpscr & 0x0300_0000) as u64);
    if old != new {
        restore_float_mode(new);
    }
    old
}

#[cfg(target_arch = "aarch64")]
fn fpcr() -> u64 {
    let fpcr: u64;
    unsafe { std::arch::asm!("mrs {fpcr}, fpcr", fpcr = out(reg) fpcr) };
    fpcr
}

#[cfg(target_arch = "aarch64")]
fn restore_float_mode(fpcr: u64) {
    unsafe { std::arch::asm!("msr fpcr, {fpcr}", fpcr = in(reg) fpcr) };
}

#[cfg(not(target_arch = "aarch64"))]
fn fpcr() -> u64 {
    0
}

#[cfg(not(target_arch = "aarch64"))]
fn restore_float_mode(_fpcr: u64) {}

pub struct HostFloatMode(u64);

impl HostFloatMode {
    pub fn keep() -> HostFloatMode {
        HostFloatMode(fpcr())
    }
}

impl Drop for HostFloatMode {
    fn drop(&mut self) {
        restore_float_mode(self.0);
    }
}

unsafe extern "C" fn interpret(ctx: *mut Context, address: u32, _opcode: u32) {
    unsafe {
        let machine = machine(ctx);
        machine.library.fallbacks.fetch_add(1, Ordering::Relaxed);
        crate::interpreted_at(address | ctx_thumb(ctx));
        let ctx = &mut *ctx;
        let system = &mut *machine.system;
        crate::dual::acquire(system);
        load(ctx, &mut system.cpu);
        system.cpu.regs[15] = address;
        let fpscr = system.cpu.vfp.fpscr;
        let exit = system.cpu.step(&mut system.memory);
        if system.cpu.vfp.fpscr != fpscr {
            float_mode(system.cpu.vfp.fpscr);
        }
        store(&system.cpu, ctx);
        crate::dual::release(system);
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
    *ENABLED.get_or_init(|| {
        let enabled = std::env::var("ZAKURO_SVC_IN_PLACE").map_or(true, |value| value != "0");
        if !enabled {
            log::info!("switch: every svc stops recompiled code, ZAKURO_SVC_IN_PLACE=0");
        }
        enabled
    })
}

unsafe extern "C" fn svc(ctx: *mut Context, number: u32) {
    unsafe {
        let machine = machine(ctx);
        let ctx = &mut *ctx;
        if !svcs_in_place() || !crate::kernel::svc::in_place(number) {
            ctx.svc = number;
            ctx.exit = EXIT_SVC;
            return;
        }
        if number == 0x28 && ctx.budget > SYSTEM_TICK_COST as i32 && log::max_level() < log::LevelFilter::Trace {
            let ran = machine.budget.saturating_sub(ctx.budget).max(0) as u64;
            let now = machine.cycles + ran;
            let mut spin = machine.spin;
            let cost = crate::kernel::svc::tick_cost(&mut spin, now);
            if now + cost < machine.due
                && ctx.budget > cost as i32
                && machine.gpu_done.as_ref().is_none_or(|done| done.load(Ordering::Acquire) == 0)
                && !crate::dual::kicked(machine.core)
            {
                let tick = now.max(machine.floor);
                ctx.r[0] = tick as u32;
                ctx.r[1] = (tick >> 32) as u32;
                machine.spin = spin;
                machine.ran += ran;
                machine.cycles = now + cost;
                ctx.budget -= cost as i32;
                machine.budget = ctx.budget;
                machine.went_on += 1;
                machine.notes[machine.noted % crate::HISTORY_LENGTH] = ctx.r[15] | ctx.thumb as u32;
                machine.noted += 1;
                return;
            }
        }
        let system = &mut *machine.system;
        crate::dual::acquire(system);
        noted(machine, system);
        let ran = machine.budget.saturating_sub(ctx.budget).max(0) as u64;
        machine.ran += ran;
        load(ctx, &mut system.cpu);
        system.cpu.cycles = machine.cycles + ran;
        let fpscr = system.cpu.vfp.fpscr;
        let next = system.svc_in_place(number, machine.event, machine.deadline, machine.library);
        if system.cpu.vfp.fpscr != fpscr {
            float_mode(system.cpu.vfp.fpscr);
        }
        store(&system.cpu, ctx);
        machine.cycles = system.cpu.cycles;
        match next {
            Some((budget, event)) => {
                ctx.budget = budget.min(i32::MAX as u64) as i32;
                machine.event = event;
                machine.went_on += 1;
            }
            None => {
                machine.event = None;
                machine.left = true;
                ctx.exit = EXIT_UNWIND;
            }
        }
        machine.budget = ctx.budget;
        (machine.floor, machine.due, machine.spin) =
            (system.kernel.clock_floor, due(system, machine.event, machine.deadline), system.kernel.spins[machine.core as usize]);
        crate::dual::release(system);
    }
}

fn due(system: &System, event: Option<u64>, deadline: Option<u64>) -> u64 {
    if system.profile.is_some() {
        return 0;
    }
    let due = system.next_frame_boundary.min(system.next_audio_frame).min(system.next_preempt);
    due.min(event.unwrap_or(u64::MAX)).min(deadline.unwrap_or(u64::MAX))
}

fn noted(machine: &mut Machine, system: &mut System) {
    for i in machine.noted.saturating_sub(crate::HISTORY_LENGTH)..machine.noted {
        system.history[system.history_index] = machine.notes[i % crate::HISTORY_LENGTH];
        system.history_index = (system.history_index + 1) % crate::HISTORY_LENGTH;
    }
    machine.noted = 0;
    system.kernel.spins[machine.core as usize] = machine.spin;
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
    cpu.exclusive_value = ctx.exclusive_value;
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
    ctx.exclusive_value = cpu.exclusive_value;
    ctx.tls = cpu.cp15.thread_id_ro;
}

impl Library {
    pub fn open(path: &Path) -> Result<Library, String> {
        let code = recomp_abi::Library::open(path)?;
        code.set_shared(crate::dual::enabled(1) || crate::dual::enabled(2));
        Ok(Library::new(code))
    }

    pub fn linked(linked: &Linked) -> Result<Library, String> {
        recomp_abi::Library::linked(linked).map(Library::new)
    }

    pub fn needs_fastmem(&self) -> bool {
        self.code.needs_fastmem()
    }

    pub fn code_mods(&self) -> Option<(u64, &[u8])> {
        self.code.code_mods()
    }

    pub fn knows_modules(&self) -> bool {
        self.code.knows_modules()
    }

    pub fn made_for(&self, program_id: u64, code: &[u8]) -> bool {
        self.code.made_for(program_id, code)
    }

    pub fn module_hash(&self, name: &str) -> Option<u64> {
        self.code.module_hash(name)
    }

    fn new(code: recomp_abi::Library) -> Library {
        Library {
            code,
            fallbacks: AtomicU64::new(0),
            in_place: AtomicU64::new(0),
            found: [Library::nothing_found(), Library::nothing_found(), Library::nothing_found()],
            placings: AtomicU64::new(0),
            seen: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
            taken: RwLock::default(),
            any_taken: AtomicBool::new(false),
        }
    }

    pub fn knows_code(&self) -> bool {
        self.code.knows_code()
    }

    pub(crate) fn take_out(&self, changed: &[std::ops::Range<u32>], also: bool) -> Result<usize, String> {
        let mut taken = self.taken.write().unwrap_or_else(PoisonError::into_inner);
        let mut homes = self.code.homes(changed);
        if also {
            if homes.is_subset(taken.homes()) {
                return Ok(taken.homes().len());
            }
            homes.extend(taken.homes());
        }
        let (count, before) = (homes.len(), taken.homes().len());
        let done = taken.set(&self.code, homes);
        self.any_taken.store(!taken.codes.is_empty(), Ordering::Release);
        self.placings.fetch_add(1, Ordering::Release);
        if count != before {
            log::log!(if also { log::Level::Debug } else { log::Level::Info }, "{count} functions changed since the game was built, the interpreter runs them");
        }
        done.map(|()| count)
    }

    pub fn taken_out(&self, address: u32) -> bool {
        self.any_taken.load(Ordering::Acquire) && self.code.lookup(address).is_some_and(|code| self.is_taken(code))
    }

    fn is_taken(&self, code: Code) -> bool {
        self.taken.read().unwrap_or_else(PoisonError::into_inner).codes.contains(&(code as usize))
    }

    fn nothing_found() -> Box<[Found]> {
        (0..FOUND).map(|_| Cell::new((u32::MAX, None))).collect()
    }

    pub fn fallbacks(&self) -> u64 {
        self.fallbacks.load(Ordering::Relaxed)
    }

    pub fn in_place(&self) -> u64 {
        self.in_place.load(Ordering::Relaxed)
    }

    pub fn describe(&self) -> String {
        self.code.describe()
    }

    fn lookup(&self, address: u32) -> Option<Code> {
        let core = if crate::dual::any_active() { crate::dual::core() as usize } else { 0 };
        let placings = self.placings.load(Ordering::Acquire);
        if self.seen[core].load(Ordering::Relaxed) != placings {
            for slot in self.found[core].iter() {
                slot.set((u32::MAX, None));
            }
            self.seen[core].store(placings, Ordering::Relaxed);
        }
        let slot = &self.found[core][slot(address)];
        match slot.get() {
            (seen, code) if seen == address => code,
            _ => {
                let mut code = self.code.lookup(address);
                if self.any_taken.load(Ordering::Acquire) {
                    code = code.filter(|&code| !self.is_taken(code));
                }
                slot.set((address, code));
                code
            }
        }
    }

    pub fn has_code(&self, address: u32) -> bool {
        self.lookup(address).is_some()
    }

    pub fn place(&self, name: &str, base: u32) {
        let Some(index) = self.code.module_index(name) else { return };
        self.code.place(index, base);
        self.placings.fetch_add(1, Ordering::Release);
        if base != 0 {
            log::info!("recompiled code for {name} runs at 0x{base:08X}");
        }
    }

    pub fn forget(&self) {
        self.placings.fetch_add(1, Ordering::Release);
    }

    pub fn run(&self, system: &mut System, budget: u64, deadline: Option<u64>, event: Option<u64>) -> (u64, Stop, Option<u64>) {
        let budget = budget.min(i32::MAX as u64) as i32;
        let cycles = system.cpu.cycles;
        let (read_pages, write_pages) = system.memory.page_tables();
        let fastmem = system.memory.fastmem();
        let vfp = system.cpu.vfp.regs.as_mut_ptr();
        let fpscr: *mut u32 = &mut system.cpu.vfp.fpscr;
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
            fastmem,
            exclusive_value: 0,
        };
        store(&system.cpu, &mut ctx);
        float_mode(system.cpu.vfp.fpscr);
        let (floor, due, spin) = (system.kernel.clock_floor, due(system, event, deadline), system.kernel.spins[crate::dual::core() as usize]);
        let gpu_done = system.gpu_queue.as_ref().map_or(std::ptr::null(), |queue| &*queue.finished as *const AtomicUsize);
        let system: *mut System = system;
        let mut machine = Machine {
            system,
            library: self,
            pending: None,
            cycles,
            budget,
            ran: 0,
            deadline,
            event,
            left: false,
            went_on: 0,
            core: crate::dual::core(),
            floor,
            due,
            gpu_done,
            notes: [0; crate::HISTORY_LENGTH],
            noted: 0,
            spin,
        };
        ctx.user = &mut machine as *mut Machine as *mut c_void;

        let lets_go = crate::dual::lets_go();
        if lets_go {
            unsafe { crate::dual::release(&mut *system) };
        }
        let stop = loop {
            if ctx.budget <= 0 {
                break Stop::Left;
            }
            let Some(code) = self.lookup(ctx.r[15] | ctx.thumb as u32) else {
                break Stop::Left;
            };
            ctx.exit = 0;
            ctx.depth = 0;
            unsafe { code(&mut ctx) };
            if let Some(exit) = machine.pending.take() {
                break Stop::Exit(exit);
            }
            if machine.left {
                break Stop::Left;
            }
            match ctx.exit {
                EXIT_SVC => break Stop::Svc(ctx.svc),
                EXIT_BUDGET if machine.went_on != 0 && ctx.budget == machine.budget => break Stop::Declined,
                EXIT_BUDGET => break Stop::Left,
                _ => {}
            }
        };
        if lets_go {
            unsafe { crate::dual::acquire(&mut *system) };
        }
        if machine.went_on != 0 {
            self.in_place.fetch_add(machine.went_on, Ordering::Relaxed);
        }
        noted(&mut machine, unsafe { &mut *system });

        let cpu = unsafe { &mut (*system).cpu };
        load(&ctx, cpu);
        let ran = machine.budget.saturating_sub(ctx.budget.max(0)).max(0) as u64;
        cpu.cycles = machine.cycles + ran;
        (machine.ran + ran, stop, machine.event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_float_mode_flushes_on_arm64_and_goes_back() {
        let subnormal = || std::hint::black_box(f32::from_bits(1)) * std::hint::black_box(1.0);
        let host = float_mode(0x0300_0000);
        let flushed = std::hint::black_box(subnormal());
        restore_float_mode(host);
        assert_eq!(flushed.to_bits(), if cfg!(target_arch = "aarch64") { 0 } else { 1 });
        assert_eq!(subnormal().to_bits(), 1);
    }

    #[test]
    fn arm_and_thumb_code_use_every_slot() {
        let arm: std::collections::BTreeSet<usize> = (0..FOUND as u32).map(|i| slot(0x0010_0000 + 4 * i)).collect();
        let thumb: std::collections::BTreeSet<usize> = (0..FOUND as u32).map(|i| slot(0x0010_0001 + 2 * i)).collect();
        assert!(arm.len() > FOUND * 3 / 4, "{} of {FOUND}", arm.len());
        assert!(thumb.len() > FOUND * 3 / 4, "{} of {FOUND}", thumb.len());
    }
}
