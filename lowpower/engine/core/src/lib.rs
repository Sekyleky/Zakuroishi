pub mod cheats;
pub mod cores;
pub mod cro;
pub mod dual;
pub mod hints;
pub mod live;
pub mod kernel;
pub mod loader;
pub mod memory;
pub use recomp_abi::{folders, found, mods};
pub mod replay;
pub mod recompiled;
pub mod services;
pub mod state;
pub mod wireless;
pub mod room;
pub mod nasc;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use zakuro_common::memory_map::*;
use zakuro_common::ConsoleModel;
use zakuro_cpu::{Cpu, Exit};
use zakuro_fs::Title;
use zakuro_gpu::{Gpu, GpuMemory, Renderer, SoftwareRenderer};

use kernel::thread::{ThreadId, WaitResult, WaitSyscall, THREAD_EXIT_MAGIC};
use kernel::Kernel;
use memory::{Memory, MemoryState, Permission};
use services::hid::InputState;
use services::ServiceState;

#[derive(Debug, Clone)]
pub struct Config {
    pub model: ConsoleModel,
    pub new3ds: bool,
    pub region: u8,
    pub language: u8,
    pub user_name: String,
    pub slider_3d: f32,
    pub recompiled: Option<std::path::PathBuf>,
    pub linked: Option<recompiled::Linked>,
    pub find_recompiled: bool,
    pub data_dir: Option<std::path::PathBuf>,
    pub hardware_renderer: bool,
    pub software_draws: bool,
    pub resolution: f32,
    pub clock: Option<u64>,
    pub play_coins: u16,
    pub romfs_mods: Vec<std::path::PathBuf>,
    pub exheader: Option<(String, std::path::PathBuf)>,
    pub wireless: Option<wireless::Settings>,
    pub identity: Option<wireless::Mac>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            model: ConsoleModel::Old3ds,
            new3ds: false,
            region: services::cfg::REGION_USA,
            language: services::cfg::LANGUAGE_ENGLISH,
            user_name: "Zakuro".into(),
            slider_3d: 0.0,
            recompiled: None,
            linked: None,
            find_recompiled: false,
            data_dir: None,
            hardware_renderer: false,
            software_draws: false,
            resolution: 1.0,
            clock: None,
            play_coins: services::fs::FIRST_PLAY_COINS,
            romfs_mods: Vec::new(),
            exheader: None,
            wireless: None,
            identity: None,
        }
    }
}

fn exact_events() -> bool {
    static EXACT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *EXACT.get_or_init(|| {
        let exact = std::env::var_os("ZAKURO_EXACT_EVENTS").is_some();
        if exact {
            log::info!("switch: exact event timing, ZAKURO_EXACT_EVENTS");
        }
        exact
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameOutcome {
    Completed,
    Exited,
    Faulted,
}

pub type Screen = (std::sync::Arc<Vec<u8>>, u32, u32);

pub struct System {
    pub cpu: Box<Cpu>,
    pub memory: Memory,
    pub kernel: Kernel,
    pub services: ServiceState,
    pub gpu: Gpu,
    pub renderer: Box<dyn Renderer>,
    pub title: Option<Title>,
    pub config: Config,

    pub exited: bool,
    pub broke: bool,
    pub debug_output: String,
    pub unimplemented_svcs: BTreeSet<u32>,
    pub services_seen: BTreeSet<String>,
    pub lcd_force_black: bool,
    pub realtime_gpu: bool,
    pub frame_due: Option<std::time::Instant>,
    pub game_saving: bool,
    showing: [Option<zakuro_gpu::ScreenRef>; 2],
    panel: (Option<([Option<[i32; 4]>; 2], Option<(i32, i32)>, bool, bool, usize)>, u32),
    screen_buffers: Vec<u32>,
    flushed: Vec<(u32, u32)>,
    pub cro: cro::CroManager,
    pub fatal_errors: Vec<String>,
    undefined_seen: BTreeMap<u32, u32>,
    pub prefetch_aborts: BTreeMap<u32, u32>,
    history: [u32; HISTORY_LENGTH],
    history_index: usize,
    library_left: (u32, &'static str, Option<ThreadId>),
    hints_logged: u32,
    pub frames: u64,
    pub(crate) boot_clock: u64,
    next_frame_boundary: u64,
    frame_cycles: u64,
    frame_began: u64,
    next_audio_frame: u64,
    next_preempt: u64,
    core1_cycles: u64,
    core2_cycles: u64,

    pub profile: Option<BTreeMap<(String, u32), u64>>,

    pub recompiled: Option<std::sync::Arc<recompiled::Library>>,
    pub hints: Option<hints::Hints>,
    gpu_queue: Option<GpuQueue>,
    pub interpreted_instructions: u64,
    pub recompiled_instructions: u64,
}

pub const CYCLES_PER_FRAME: u64 = kernel::thread::CPU_CLOCK_HZ / 60;

pub const CYCLES_PER_AUDIO_FRAME: u64 = 160 * 8192;
pub const AUDIO_SAMPLE_RATE: f64 = kernel::thread::CPU_CLOCK_HZ as f64 / 8192.0;

pub const PREEMPT_INTERVAL: u64 = 8192;
pub(crate) const CORE1_WINDOW: u64 = 4 * PREEMPT_INTERVAL;
const CORE1_SHARE: u64 = 25;

const HISTORY_LENGTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    Ran,
    Exited,
    Faulted,
}

pub(crate) struct Needed;

impl Drop for Needed {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::process::abort();
        }
    }
}

impl System {
    pub fn new(config: Config) -> System {
        let boot_clock = config.clock.unwrap_or_else(memory::config::host_clock);
        let app_bytes = 64 * 1024 * 1024;
        let mut services = ServiceState::default();
        if let Some(dir) = &config.data_dir {
            services.fs.user_dir = dir.join("user");
        }
        System {
            cpu: Box::new(Cpu::new()),
            memory: Memory::new(config.new3ds, app_bytes).with_linear_base(linear_heap_base(config.new3ds)),
            kernel: Kernel::new(0, memory::MemoryRegion::Application, linear_heap_base(config.new3ds)),
            services,
            gpu: Gpu::new(),
            renderer: Box::new(SoftwareRenderer::default()),
            title: None,
            config,
            exited: false,
            broke: false,
            debug_output: String::new(),
            unimplemented_svcs: BTreeSet::new(),
            services_seen: BTreeSet::new(),
            lcd_force_black: false,
            realtime_gpu: false,
            showing: [None, None],
            panel: (None, 0),
            screen_buffers: Vec::new(),
            flushed: Vec::new(),
            cro: cro::CroManager::default(),
            fatal_errors: Vec::new(),
            undefined_seen: BTreeMap::new(),
            prefetch_aborts: BTreeMap::new(),
            history: [0; HISTORY_LENGTH],
            history_index: 0,
            library_left: (0, "", None),
            hints_logged: 0,
            frames: 0,
            boot_clock,
            next_frame_boundary: CYCLES_PER_FRAME,
            frame_cycles: CYCLES_PER_FRAME,
            frame_began: 0,
            frame_due: None,
            game_saving: false,
            next_audio_frame: CYCLES_PER_AUDIO_FRAME,
            next_preempt: PREEMPT_INTERVAL,
            core1_cycles: 0,
            core2_cycles: 0,
            profile: None,
            recompiled: None,
            hints: None,
            gpu_queue: None,
            interpreted_instructions: 0,
            recompiled_instructions: 0,
        }
    }

    pub fn map_tls_page(&mut self, thread: ThreadId) {
        let tls = self.kernel.thread(thread).tls;
        let page = tls & !PAGE_MASK;
        if self.memory.mapping_at(page).is_some() {
            return;
        }
        let Some(block) = self
            .memory
            .phys
            .allocate(memory::MemoryRegion::Base, PAGE_SIZE)
        else {
            log::error!("out of memory allocating a TLS page");
            return;
        };
        self.memory.map(
            page,
            block.addr,
            PAGE_SIZE,
            Permission::RW,
            MemoryState::Locked,
        );
        // TLS must start zeroed
        self.memory.zero_physical(block.addr, PAGE_SIZE);
    }

    pub fn run_frame(&mut self) -> FrameOutcome {
        let _host = recompiled::HostFloatMode::keep();
        let input = self.services.hid.input;
        services::hid::update(self, input);
        services::mic::update(self);
        let deadline = self.next_frame_boundary;
        self.frame_began = self.cpu.cycles;
        while self.cpu.cycles < deadline {
            match self.step(Some(deadline)) {
                StepOutcome::Ran => {}
                StepOutcome::Exited => return FrameOutcome::Exited,
                StepOutcome::Faulted => return FrameOutcome::Faulted,
            }
        }
        self.next_frame_boundary = self.cpu.cycles + self.frame_cycles;
        self.end_frame();
        for core in [1, 2] {
            if dual::active(core) {
                dual::wait_for(self, core, dual::FRAME_END);
            }
        }
        FrameOutcome::Completed
    }

    pub fn set_vblanks(&mut self, per_second: f64) {
        self.frame_cycles = (kernel::thread::CPU_CLOCK_HZ as f64 / per_second) as u64;
    }

    pub fn step(&mut self, deadline: Option<u64>) -> StepOutcome {
        if self.exited {
            return StepOutcome::Exited;
        }
        if self.broke {
            return StepOutcome::Faulted;
        }

        if self.cpu.cycles >= self.next_frame_boundary {
            self.next_frame_boundary = self.cpu.cycles + self.frame_cycles;
            self.end_frame();
        }
        if self.cpu.cycles >= self.next_audio_frame {
            self.next_audio_frame = self.cpu.cycles + CYCLES_PER_AUDIO_FRAME;
            self.audio_frame();
        }

        if self.kernel.reschedule_pending || self.kernel.current_thread.is_none() {
            self.reschedule();
        }
        if self.kernel.core == 0 && dual::any_active() {
            dual::first_step(self);
        }
        if self.kernel.core == 0 && (self.kernel.current_thread.is_none() || self.cpu.cycles >= self.core1_cycles + CORE1_WINDOW) && self.kernel.core1_ready() {
            if dual::active(1) {
                self.core1_cycles = self.cpu.cycles;
                self.hand_window(1);
            } else {
                self.run_core1();
            }
            if self.kernel.reschedule_pending || self.kernel.current_thread.is_none() {
                self.reschedule();
            }
        }
        if self.kernel.core == 0 && dual::active(2) && (self.kernel.current_thread.is_none() || self.cpu.cycles >= self.core2_cycles + CORE1_WINDOW) && self.kernel.core2_ready() {
            self.core2_cycles = self.cpu.cycles;
            self.hand_window(2);
            if self.kernel.reschedule_pending || self.kernel.current_thread.is_none() {
                self.reschedule();
            }
        }
        if self.kernel.core == 0 && dual::any_active() {
            for core in [1, 2] {
                if dual::active(core) {
                    dual::wait_for(self, core, dual::AHEAD);
                }
            }
            if self.kernel.reschedule_pending || self.kernel.current_thread.is_none() {
                self.reschedule();
            }
        }

        if self.kernel.core == 0 && self.kernel.current_thread.is_none() && self.gpu_busy() {
            if !self.realtime_gpu {
                let start = std::time::Instant::now();
                if dual::any_active() {
                    dual::release(self);
                    self.wait_gpu_idle();
                    dual::acquire(self);
                }
                self.wait_gpu();
                GPU_IDLE_WAITED.fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
                self.kernel.reschedule_pending = true;
                return StepOutcome::Ran;
            }
            if self.gpu_interrupts() {
                self.kernel.reschedule_pending = true;
                return StepOutcome::Ran;
            }
        }
        if self.kernel.current_thread.is_none() {
            let mut limit = deadline.unwrap_or(self.cpu.cycles + self.frame_cycles);
            if self.kernel.core == 0 && (self.kernel.core1_ready() || dual::active(2) && self.kernel.core2_ready()) {
                limit = limit.min(self.cpu.cycles + CORE1_WINDOW);
            }
            if self.services.dsp.running {
                limit = limit.min(self.next_audio_frame);
            }
            let target = match self.kernel.next_event() {
                Some(tick) if tick > self.cpu.cycles => tick.min(limit),
                _ => limit,
            };
            if self.kernel.core == 0 && self.realtime_gpu && target > self.cpu.cycles {
                if let Some(cycles) = self.wait_gpu_until(target) {
                    self.cpu.cycles = cycles;
                    self.kernel.reschedule_pending = true;
                    return StepOutcome::Ran;
                }
            }
            self.cpu.cycles = target;
            self.kernel.reschedule_pending = true;
            return StepOutcome::Ran;
        }
        self.execute(deadline)
    }

    fn execute(&mut self, deadline: Option<u64>) -> StepOutcome {
        if self.cpu.regs[15] == THREAD_EXIT_MAGIC {
            if let Some(id) = self.kernel.current_thread {
                self.kernel.end_thread(id);
            }
            return StepOutcome::Ran;
        }

        let pc = self.cpu.regs[15];
        if !self.memory.is_executable(pc) {
            let count = self.prefetch_aborts.entry(pc).or_insert(0);
            *count += 1;
            if *count == 1 {
                let thread = self
                    .kernel
                    .current()
                    .map_or("?".to_owned(), |t| t.name.clone());
                log::error!(
                    "prefetch abort: {thread} branched to unmapped 0x{pc:08X} from 0x{:08X}",
                    self.cpu.regs[14]
                );
                log::error!("{:?}", self.cpu);
                log::error!("the instructions leading here were:");
                let recent = self.recent_instructions();
                for &entry in recent.iter().rev().take(8).rev() {
                    let address = entry & !1;
                    let mut bytes = [0u8; 8];
                    self.memory.read_bytes(address & !3, &mut bytes);
                    log::error!(
                        "  0x{address:08X} {} [{:02X?}]",
                        if entry & 1 != 0 { "T" } else { "A" },
                        bytes
                    );
                }
                self.fatal_errors.push(format!(
                    "branch to unmapped 0x{pc:08X} (lr 0x{:08X})",
                    self.cpu.regs[14]
                ));
            }
            if let Some(id) = self.kernel.current_thread {
                self.kernel.end_thread(id);
            }
            return StepOutcome::Ran;
        }

        self.note(pc);

        let exit = match self.run_recompiled(deadline) {
            Some(exit) => {
                if let Some(hints) = &mut self.hints {
                    hints.library_ran();
                }
                exit
            }
            None => {
                self.interpreted_instructions += 1;
                let (pc, thumb) = (self.cpu.regs[15], self.cpu.cpsr.thumb);
                interpreted_at(pc | thumb as u32);
                if let (Some(hints), Some(library)) = (&mut self.hints, &self.recompiled) {
                    let missing = !library.has_code(pc | thumb as u32) && !library.taken_out(pc | thumb as u32);
                    if hints.interpreted(pc, thumb, missing) && self.hints_logged < 300 {
                        self.hints_logged += 1;
                        let before = self.history[(self.history_index + HISTORY_LENGTH - 2) % HISTORY_LENGTH];
                        let (left, why, thread) = self.library_left;
                        log::info!(
                            "new hint {:08X}: the step before was at {before:08X}, the library last stopped at {left:08X} ({why}) in thread {thread:?}, now thread {:?}",
                            pc | thumb as u32,
                            self.kernel.current_thread
                        );
                    }
                }
                self.cpu.step(&mut self.memory)
            }
        };
        match exit {
            None => {}
            Some(Exit::Supervisor(number)) => {
                self.gpu_interrupts();
                kernel::svc::dispatch(self, number);
            }
            Some(Exit::Undefined { pc, opcode }) => {
                let count = self.undefined_seen.entry(pc).or_insert(0);
                *count += 1;
                if *count == 1 {
                    log::error!("undefined instruction 0x{opcode:08X} at 0x{pc:08X}");
                    log::error!("{:?}", self.cpu);
                }
                let step = if self.cpu.cpsr.thumb { 2 } else { 4 };
                self.cpu.regs[15] = pc.wrapping_add(step);
            }
            Some(Exit::Breakpoint { pc, imm }) => {
                log::warn!("bkpt #{imm} at 0x{pc:08X}");
                let step = if self.cpu.cpsr.thumb { 2 } else { 4 };
                self.cpu.regs[15] = pc.wrapping_add(step);
            }
            Some(Exit::Halted) => {
                self.cpu.resume();
                self.kernel.reschedule_pending = true;
            }
            Some(Exit::Timeout) => {}
        }
        self.fault_noted(pc);
        self.preempt();

        if self.exited {
            StepOutcome::Exited
        } else if self.broke {
            StepOutcome::Faulted
        } else {
            StepOutcome::Ran
        }
    }

    fn run_recompiled(&mut self, deadline: Option<u64>) -> Option<Option<Exit>> {
        const OVERRUN_BUDGET: u64 = 1024;
        if !self.recompiled.as_ref()?.has_code(self.cpu.regs[15] | self.cpu.cpsr.thumb as u32) {
            return None;
        }
        let Some((budget, event)) = self.recompiled_budget(deadline) else {
            return Some(None);
        };
        let library = self.recompiled.clone()?;
        let (mut ran, mut stop, mut event) = library.run(self, budget, deadline, event);
        let declined = matches!(stop, recompiled::Stop::Declined) || ran == 0 && matches!(stop, recompiled::Stop::Left);
        if !exact_events() && declined {
            if let Some((budget, next)) = self.recompiled_budget(deadline) {
                let more;
                (more, stop, event) = library.run(self, budget.max(OVERRUN_BUDGET), deadline, next);
                ran += more;
            }
        }
        self.recompiled_instructions += ran;
        let why = match stop {
            recompiled::Stop::Svc(_) => "an svc",
            recompiled::Stop::Exit(_) => "an instruction it interpreted stopped",
            recompiled::Stop::Left if ran == 0 => "no budget for a block",
            recompiled::Stop::Left => "out of budget or out of its code",
            recompiled::Stop::Declined => "no budget for a block after an svc it ran",
        };
        self.library_left = (self.cpu.regs[15] | self.cpu.cpsr.thumb as u32, why, self.kernel.current_thread);
        if event.is_some_and(|tick| self.cpu.cycles >= tick) {
            self.kernel.reschedule_pending = true;
        }
        if ran == 0 && matches!(stop, recompiled::Stop::Left) || matches!(stop, recompiled::Stop::Declined) {
            return None;
        }
        Some(match stop {
            recompiled::Stop::Svc(number) => Some(Exit::Supervisor(number)),
            recompiled::Stop::Exit(exit) => Some(exit),
            recompiled::Stop::Left | recompiled::Stop::Declined => None,
        })
    }

    fn recompiled_budget(&mut self, deadline: Option<u64>) -> Option<(u64, Option<u64>)> {
        let mut limit = self.next_frame_boundary.min(self.next_audio_frame);
        let (event, others, core1, core2) = self.kernel.outlook();
        debug_assert_eq!(
            (event, others, core1, core2 && dual::active(2)),
            (self.kernel.next_event(), self.kernel.others_ready(), self.kernel.core1_ready(), dual::active(2) && self.kernel.core2_ready())
        );
        if let Some(tick) = event {
            if tick <= self.cpu.cycles {
                self.kernel.reschedule_pending = true;
                return None;
            }
            limit = limit.min(tick);
        }
        if others || self.kernel.core == 0 && (core1 || dual::active(2) && core2) {
            limit = limit.min(self.next_preempt);
        }
        if let Some(deadline) = deadline {
            limit = limit.min(deadline);
        }
        Some((limit.saturating_sub(self.cpu.cycles).max(1), event))
    }

    pub(crate) fn svc_in_place(
        &mut self,
        number: u32,
        event: Option<u64>,
        deadline: Option<u64>,
        library: &recompiled::Library,
    ) -> Option<(u64, Option<u64>)> {
        let thread = self.kernel.current_thread;
        let resume = (self.cpu.regs[15], self.cpu.cpsr.thumb);
        if event.is_some_and(|tick| self.cpu.cycles >= tick) {
            self.kernel.reschedule_pending = true;
        }
        if let Some(hints) = &mut self.hints {
            hints.library_ran();
        }
        self.gpu_interrupts();
        kernel::svc::dispatch(self, number);
        self.fault_noted(resume.0);
        self.preempt();
        let cycles = self.cpu.cycles;
        if self.exited || self.broke || deadline.is_some_and(|deadline| cycles >= deadline) {
            return None;
        }
        if cycles >= self.next_frame_boundary || cycles >= self.next_audio_frame {
            return None;
        }
        if self.kernel.reschedule_pending || self.kernel.current_thread.is_none() {
            self.reschedule();
        }
        let (pc, thumb) = (self.cpu.regs[15], self.cpu.cpsr.thumb);
        if self.kernel.current_thread != thread || (pc, thumb) != resume || !self.memory.is_executable(pc) || !library.has_code(pc | thumb as u32)
        {
            return None;
        }
        self.note(pc);
        self.recompiled_budget(deadline)
    }

    fn run_core1(&mut self) {
        let now = self.cpu.cycles;
        let share = match self.services.apt.cpu_time_limit {
            share @ 1..=100 => share as u64,
            _ => CORE1_SHARE,
        };
        let end = self.core1_cycles + now.saturating_sub(self.core1_cycles) * share / 100;
        self.kernel.switch_core(&mut self.cpu, 1);
        self.cpu.cycles = self.core1_cycles;
        self.kernel.clock_floor = now;
        while self.cpu.cycles < end && !self.exited && !self.broke {
            self.step(Some(end));
            if self.kernel.current_thread.is_none() && !self.kernel.core1_ready() {
                break;
            }
        }
        self.kernel.clock_floor = 0;
        self.kernel.switch_core(&mut self.cpu, 0);
        (self.core1_cycles, self.cpu.cycles) = (now, now);
    }

    fn hand_window(&mut self, core: u8) {
        let now = self.cpu.cycles;
        if self.kernel.current_thread.is_none() {
            dual::wait_for(self, core, dual::NOTHING_TO_RUN);
            dual::run_as(self, core, |system| system.core_window(core, now));
        } else {
            dual::request(core, now);
        }
    }

    pub(crate) fn core_window(&mut self, core: u8, now: u64) {
        let base = dual::base(core);
        let share = match self.services.apt.cpu_time_limit {
            _ if core == 2 => 100,
            share @ 1..=100 => share as u64,
            _ => CORE1_SHARE,
        };
        let end = base + now.saturating_sub(base) * share / 100;
        let ready = |kernel: &kernel::Kernel| if core == 2 { kernel.core2_ready() } else { kernel.core1_ready() };
        self.cpu.cycles = base;
        self.kernel.clock_floor = now;
        self.kernel.reschedule_pending = true;
        while self.cpu.cycles < end && !self.exited && !self.broke {
            if self.kernel.reschedule_pending || self.kernel.current_thread.is_none() {
                self.reschedule();
            }
            if self.kernel.current_thread.is_none() {
                match self.kernel.next_event() {
                    Some(tick) if tick > self.cpu.cycles => self.cpu.cycles = tick.min(end),
                    _ => self.cpu.cycles = end,
                }
                self.kernel.reschedule_pending = true;
            } else {
                self.execute(Some(end));
            }
            if self.kernel.current_thread.is_none() && !ready(&self.kernel) {
                break;
            }
        }
        dual::caught_up(core, now, self.cpu.cycles.saturating_sub(base));
        self.kernel.clock_floor = 0;
        self.cpu.cycles = now;
    }

    fn reschedule(&mut self) {
        let changes = dual::any_active().then(|| self.kernel.changes());
        self.kernel.reschedule_pending = false;
        let tick = self.cpu.cycles;
        self.kernel.schedule(&mut self.cpu, tick);
        self.apply_wait_result();
        if changes.is_some_and(|changes| changes != self.kernel.changes()) {
            dual::touched();
        }
    }

    fn note(&mut self, pc: u32) {
        self.history[self.history_index] = pc | self.cpu.cpsr.thumb as u32;
        self.history_index = (self.history_index + 1) % HISTORY_LENGTH;
        if self.profile.is_some() {
            self.sample();
        }
    }

    fn fault_noted(&mut self, pc: u32) {
        if let Some(address) = self.memory.new_fault.take() {
            let thread = self.kernel.current().map_or("?".to_owned(), |t| t.name.clone());
            log::warn!("access to unmapped guest address 0x{address:08X} by {thread} at 0x{pc:08X}");
        }
    }

    fn preempt(&mut self) {
        if self.cpu.cycles >= self.next_preempt {
            self.next_preempt = self.cpu.cycles + PREEMPT_INTERVAL;
            self.kernel.reschedule_pending = true;
        }
    }

    pub fn recent_instructions(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(HISTORY_LENGTH);
        for offset in 0..HISTORY_LENGTH {
            let entry = self.history[(self.history_index + offset) % HISTORY_LENGTH];
            if entry != 0 {
                out.push(entry);
            }
        }
        out
    }

    pub fn enable_profiler(&mut self) {
        self.profile = Some(BTreeMap::new());
    }

    pub fn hot_spots(&self, count: usize) -> Vec<(String, u32, u64)> {
        let Some(profile) = &self.profile else {
            return Vec::new();
        };
        let mut entries: Vec<(String, u32, u64)> = profile
            .iter()
            .map(|((thread, pc), hits)| (thread.clone(), *pc, *hits))
            .collect();
        entries.sort_by_key(|&(_, _, hits)| std::cmp::Reverse(hits));
        entries.truncate(count);
        entries
    }

    fn sample(&mut self) {
        let Some(id) = self.kernel.current_thread else {
            return;
        };
        let name = self.kernel.thread(id).name.clone();
        let pc = self.cpu.regs[15];
        if let Some(profile) = &mut self.profile {
            *profile.entry((name, pc)).or_insert(0) += 1;
        }
    }

    fn apply_wait_result(&mut self) {
        let Some(id) = self.kernel.current_thread else {
            return;
        };
        let thread = &self.kernel.threads[id as usize];
        if thread.wait_result.is_none() && thread.wait_syscall.is_none() {
            return;
        }
        let thread = self.kernel.thread_mut(id);
        let (Some(result), Some(syscall)) = (thread.wait_result.take(), thread.wait_syscall.take())
        else {
            return;
        };

        match (syscall, result) {
            (WaitSyscall::WaitSynchronization1, WaitResult::Signaled(_)) => {
                self.cpu.regs[0] = 0;
            }
            (WaitSyscall::WaitSynchronizationN, WaitResult::Signaled(index)) => {
                self.cpu.regs[0] = 0;
                self.cpu.regs[1] = index as u32;
            }
            (WaitSyscall::ArbitrateAddress, WaitResult::Signaled(_)) => {
                self.cpu.regs[0] = 0;
            }
            (_, WaitResult::TimedOut) => {
                self.cpu.regs[0] = zakuro_common::result::errors::TIMEOUT.0;
            }
            (WaitSyscall::SleepThread, _) => {
                self.cpu.regs[0] = 0;
            }
        }
    }

    fn end_frame(&mut self) {
        dual::touched();
        self.frames += 1;
        if self.frames % 60 == 1 {
            cores::keep_frame_threads_off_slow_cores();
        }
        if dual::any_active() && self.frames.is_multiple_of(600) {
            dual::report();
        }
        for core in [1, 2] {
            if dual::enabled(core) && !dual::active(core) && self.kernel.core_used(core as i32) {
                dual::start(self, core);
            }
        }
        if self.frames.is_multiple_of(hints::SAVE_EVERY) {
            if let Some(hints) = &mut self.hints {
                hints.save();
            }
        }

        let tick = self.cpu.cycles;
        memory::config::update_datetime(self.memory.phys.shared_page_mut(), self.boot_clock, tick);

        self.kernel.timers.clear();
        for (id, object) in self.kernel.objects.iter() {
            if let kernel::object::KObject::Timer(_) = object {
                self.kernel.timers.push(id);
            }
        }

        self.gpu_work(&[], |_, renderer, _| renderer.end_frame());

        services::gsp::apply_framebuffer_updates(self);

        services::gsp::signal_interrupt(self, services::gsp::InterruptId::Pdc0);
        services::gsp::signal_interrupt(self, services::gsp::InterruptId::Pdc1);
        services::cam::frame(self);

    }

    fn audio_frame(&mut self) {
        dual::touched();
        if self.services.dsp.running {
            services::dsp::advance(self);
            services::dsp::signal_semaphore(self);
        }
        services::ir_rst::tick(self);
        services::ir::tick(self);
        services::uds::tick(self);
        services::soc::tick(self);
        services::frd::tick(self);
        services::dlp::tick(self);
    }

    pub fn take_audio(&mut self) -> Vec<[i16; 2]> {
        services::dsp::collect(self);
        std::mem::take(&mut self.services.dsp.output)
    }

    pub fn enable_async_sound(&mut self) {
        services::dsp::start_sound_thread(&mut self.services.dsp);
    }

    pub fn keyboard_request(&self) -> Option<&services::keyboard::Request> {
        services::keyboard::request(self)
    }

    pub fn answer_keyboard(&mut self, text: &str, button: usize) {
        services::keyboard::answer(self, text, button);
    }

    pub fn set_input(&mut self, input: InputState) {
        self.services.hid.input = input;
    }

    pub fn enable_async_gpu(&mut self) {
        if self.gpu_queue.is_some() {
            return;
        }
        let (jobs, receiver) = std::sync::mpsc::channel::<GpuJob>();
        let spawned = std::thread::Builder::new().name("gpu".into()).spawn(move || {
            let _needed = Needed;
            for job in receiver {
                job();
            }
        });
        if let Err(error) = spawned {
            log::warn!("no GPU thread, drawing on the CPU's, {error}");
            return;
        }
        self.gpu_queue = Some(GpuQueue { jobs, pending: Arc::default(), done: Arc::default(), finished: Arc::default(), presents: Arc::default(), waiter: Arc::default() });
    }

    fn gpu_work(&mut self, interrupts: &[services::gsp::InterruptId], work: impl FnOnce(&mut Gpu, &mut dyn Renderer, &mut GuestMemory) + 'static) {
        let linear_base = self.kernel.linear_base;
        let Some(queue) = &self.gpu_queue else {
            let mut guest = GuestMemory { linear_base, memory: &mut self.memory };
            work(&mut self.gpu, self.renderer.as_mut(), &mut guest);
            for &interrupt in interrupts {
                services::gsp::signal_interrupt(self, interrupt);
            }
            return;
        };
        let parts = Shared((&mut self.gpu as *mut Gpu, self.renderer.as_mut() as *mut dyn Renderer, &mut self.memory as *mut Memory));
        let interrupts = interrupts.to_vec();
        let (pending, done, finished, waiter) = (queue.pending.clone(), queue.done.clone(), queue.finished.clone(), queue.waiter.clone());
        pending.fetch_add(1, Ordering::AcqRel);
        let work = Shared(work);
        let job = move || {
            let (parts, work) = (parts, work);
            let (gpu, renderer, memory) = parts.0;
            unsafe {
                let mut guest = GuestMemory { linear_base, memory: &mut *memory };
                (work.0)(&mut *gpu, &mut *renderer, &mut guest);
            }
            if !interrupts.is_empty() {
                done.lock().unwrap().extend(interrupts);
                finished.fetch_add(1, Ordering::AcqRel);
                waiter.wake();
            }
            if pending.fetch_sub(1, Ordering::SeqCst) == 1 {
                waiter.wake();
            }
        };
        let _ = queue.jobs.send(Box::new(job));
    }

    pub fn stop_gpu(&mut self) {
        self.gpu_work(&[], |gpu, _, _| gpu.stop_hardware());
        self.wait_gpu();
    }

    pub fn wait_gpu(&mut self) {
        self.wait_gpu_idle();
        self.gpu_interrupts();
    }

    fn wait_gpu_until(&mut self, target: u64) -> Option<u64> {
        let queue = self.gpu_queue.as_ref()?;
        if queue.pending.load(Ordering::Acquire) == 0 {
            return None;
        }
        let (due, cycles) = (self.frame_due?, self.cpu.cycles);
        let ahead = (cycles - self.frame_began) as u128 * 1_000_000_000 / kernel::thread::CPU_CLOCK_HZ as u128;
        let until = due + std::time::Duration::from_nanos(ahead as u64);
        if std::time::Instant::now() >= until {
            return None;
        }
        let (finished, pending, waiter) = (queue.finished.clone(), queue.pending.clone(), queue.waiter.clone());
        let dual = dual::any_active();
        if dual {
            dual::release(self);
        }
        let done = || finished.load(Ordering::Acquire) > 0 || pending.load(Ordering::Acquire) == 0;
        waiter.wait_until(done, Some(until));
        if dual {
            dual::acquire(self);
        }
        Some(if done() { cycles } else { target })
    }

    fn wait_gpu_idle(&self) {
        let Some(queue) = &self.gpu_queue else { return };
        if queue.pending.load(Ordering::Acquire) > 0 {
            count_wait(&GPU_WAITED, || queue.waiter.wait(|| queue.pending.load(Ordering::SeqCst) == 0));
        }
    }

    fn gpu_interrupts(&mut self) -> bool {
        let Some(queue) = &self.gpu_queue else { return false };
        if queue.finished.load(Ordering::Acquire) == 0 {
            return false;
        }
        queue.finished.store(0, Ordering::Release);
        dual::touched();
        let finished = std::mem::take(&mut *queue.done.lock().unwrap());
        for interrupt in finished {
            services::gsp::signal_interrupt(self, interrupt);
        }
        true
    }

    fn gpu_busy(&self) -> bool {
        self.gpu_queue
            .as_ref()
            .is_some_and(|queue| queue.pending.load(Ordering::Acquire) > 0 || queue.finished.load(Ordering::Acquire) > 0)
    }

    pub fn skip_frames(&mut self, behind: bool, unshown: bool, most: u32) {
        self.gpu_work(&[], move |gpu, _, _| gpu.next_frame(behind, unshown, most));
    }

    pub fn set_bottom_full_rate(&mut self, full: bool) {
        self.gpu_work(&[], move |gpu, _, _| gpu.bottom_full_rate = full);
    }

    pub fn set_skip_bottom(&mut self, skip: bool) {
        self.gpu_work(&[], move |gpu, _, _| gpu.skip_bottom = skip);
    }

    pub fn set_skip_right_eye(&mut self, skip: bool) {
        self.gpu_work(&[], move |gpu, _, _| gpu.skip_right_eye = skip);
    }

    pub fn transfers(&mut self) -> u64 {
        self.wait_gpu();
        self.gpu.transfers
    }

    pub fn top_pictures(&mut self) -> u64 {
        self.wait_gpu();
        self.gpu.top_pictures
    }

    pub fn bottom_pictures(&mut self) -> u64 {
        self.wait_gpu();
        self.gpu.bottom_pictures
    }

    pub fn shown(&mut self) -> u64 {
        self.wait_gpu();
        self.gpu.shown
    }

    pub fn gpu_read_register(&mut self, offset: u32) -> u32 {
        self.wait_gpu();
        self.gpu.read_external(offset)
    }

    pub fn gpu_write_register(&mut self, offset: u32, value: u32) {
        self.wait_gpu();
        self.gpu.write_external(offset, value);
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
        for buffer in [left, right].map(|buffer| services::gsp::physical_to_virtual(self, buffer)) {
            if buffer != 0 && !self.screen_buffers.contains(&buffer) {
                if self.screen_buffers.len() == 8 {
                    self.screen_buffers.remove(0);
                }
                self.screen_buffers.push(buffer);
            }
        }
        self.gpu_work(&[], move |gpu, _, _| gpu.set_framebuffer(screen, active, left, right, stride, format));
    }

    pub fn flushed(&mut self, addr: u32, len: u32) {
        zakuro_gpu::journal::note(addr, len);
        if self.flushed.len() == 64 {
            self.flushed.remove(0);
        }
        self.flushed.push((addr, len));
    }

    pub fn submit_command_list(&mut self, paddr: u32, size: u32) {
        let flushed = std::mem::take(&mut self.flushed);
        self.gpu_work(&[services::gsp::InterruptId::P3d], move |gpu, renderer, guest| {
            gpu.process_command_list(guest, renderer, paddr, size);
            gpu.write_back_flushed(guest, &flushed);
        });
    }

    pub fn sync_gpu(&mut self, addr: u32, len: u32) {
        self.sync_gpu_from(addr, len, "other");
    }

    pub fn sync_gpu_from(&mut self, addr: u32, len: u32, from: &'static str) {
        count_sync(from);
        self.wait_gpu();
        let linear_base = self.kernel.linear_base;
        let mut guest = GuestMemory {
            linear_base,
            memory: &mut self.memory,
        };
        self.gpu.sync_memory_for(&mut guest, addr, len, from);
    }

    pub fn cpu_writes_gpu(&mut self, addr: u32, len: u32, from: &'static str) {
        count_sync(from);
        self.gpu_work(&[], move |gpu, _, _| gpu.cpu_wrote(addr, len));
    }

    pub fn overwrite_gpu(&mut self, addr: u32, len: u32, from: &'static str) {
        count_sync(from);
        self.wait_gpu();
        let linear_base = self.kernel.linear_base;
        let mut guest = GuestMemory { linear_base, memory: &mut self.memory };
        self.gpu.before_overwrite(&mut guest, addr, len);
    }

    pub fn dma(&mut self, source: u32, dest: u32, size: u32) {
        self.sync_gpu_from(source, size, "dma");
        self.overwrite_gpu(dest, size, "dma into");
        let mut data = vec![0u8; size as usize];
        self.memory.read_bytes(source, &mut data);
        self.memory.write_bytes(dest, &data);
        self.gpu.pictures += 1;
        services::gsp::signal_interrupt(self, services::gsp::InterruptId::Dma);
    }

    pub fn memory_fill(&mut self, start: u32, end: u32, value: u32, width: u32, interrupt: Option<services::gsp::InterruptId>) {
        self.gpu_work(interrupt.as_slice(), move |gpu, _, guest| gpu.memory_fill(guest, start, end, value, width));
    }

    pub fn display_transfer(
        &mut self,
        input: u32,
        output: u32,
        input_dimensions: u32,
        output_dimensions: u32,
        flags: u32,
    ) {
        let to_screen = self.gpu_queue.is_some() && {
            let output = services::gsp::physical_to_virtual(self, output);
            self.screen_buffers.iter().any(|&buffer| output.abs_diff(buffer) < 0x1000)
        };
        let interrupts: &[_] = if to_screen { &[] } else { &[services::gsp::InterruptId::Ppf] };
        self.gpu_work(interrupts, move |gpu, _, guest| {
            gpu.display_transfer(guest, input, output, input_dimensions, output_dimensions, flags);
        });
        if to_screen {
            services::gsp::signal_interrupt(self, services::gsp::InterruptId::Ppf);
        }
    }

    pub fn texture_copy(
        &mut self,
        input: u32,
        output: u32,
        size: u32,
        input_gap: u32,
        output_gap: u32,
    ) {
        self.gpu_work(&[services::gsp::InterruptId::Ppf], move |gpu, _, guest| {
            gpu.texture_copy(guest, input, output, size, input_gap, output_gap);
        });
    }

    pub fn display_capture_info(&mut self) -> [u32; 9] {
        self.wait_gpu();
        let top = self.gpu.framebuffers[0];
        let bottom = self.gpu.framebuffers[1];
        [
            top.address_left(),
            top.address_right(),
            top.format,
            top.stride,
            bottom.address_left(),
            bottom.address_right(),
            bottom.format,
            bottom.stride,
            0,
        ]
    }

    pub fn read_screen_scaled(&mut self, screen: zakuro_common::Screen) -> Screen {
        self.wait_gpu();
        let (width, height) = (screen.width(), screen.height());
        let scale = self.gpu.scale();
        if let Some(scaled) = self.scaled_screen(screen) {
            return scaled;
        }
        let native = self.read_screen(screen);
        if scale == 1 {
            return (std::sync::Arc::new(native), width, height);
        }
        (std::sync::Arc::new(grow(&native, width, scale)), width * scale, height * scale)
    }

    fn scaled_screen(&mut self, screen: zakuro_common::Screen) -> Option<Screen> {
        let (width, height) = (screen.width(), screen.height());
        let index = match screen {
            zakuro_common::Screen::Top => 0,
            zakuro_common::Screen::Bottom => 1,
        };
        let Some(now) = self.screen_ref(screen) else {
            self.showing[index] = None;
            return None;
        };
        let show = self.showing[index].replace(now).unwrap_or(now);
        let (image, scale) = self.gpu.scaled_picture(show).or_else(|| self.gpu.scaled_picture(now))?;
        Some((image, width * scale, height * scale))
    }

    fn screen_ref(&mut self, screen: zakuro_common::Screen) -> Option<zakuro_gpu::ScreenRef> {
        let mut guest = GuestMemory { linear_base: self.kernel.linear_base, memory: &mut self.memory };
        screen_ref(&mut self.gpu, &mut guest, screen, self.lcd_force_black)
    }

    pub fn present_panel(&mut self, areas: [Option<[i32; 4]>; 2], cursor: Option<(i32, i32)>, overlays: Vec<std::sync::Arc<zakuro_gpu::Overlay>>, smooth: bool, interpolate: Option<zakuro_gpu::Timing>) {
        let black = self.lcd_force_black;
        let drawn_over = overlays.iter().fold(0usize, |hash, overlay| hash.wrapping_mul(31).wrapping_add(std::sync::Arc::as_ptr(overlay) as usize));
        let layout = Some((areas, cursor, black, smooth, drawn_over));
        let forced = self.panel.0 != layout || self.panel.1 >= 5;
        self.panel = (layout, if forced { 0 } else { self.panel.1 + 1 });
        let frame = self.frames;
        let turn = self.begin_present(interpolate.is_none_or(|timing| timing.at.fract() == 0.0));
        self.gpu_work(&[], move |gpu, _, guest| {
            let state = Some((gpu.pictures, gpu.shown_address(0), gpu.shown_address(1)));
            let new = gpu.presented != state;
            let again = interpolate.is_some_and(|timing| {
                if new {
                    gpu.presented_new = timing.at;
                }
                timing.at - gpu.presented_new <= zakuro_gpu::Timing::LONGEST
            });
            if !forced && !new && !again {
                gpu.present_again(interpolate);
                end_present(turn);
                return;
            }
            gpu.presented = state;
            gpu.shown += 1;
            let ticks_since_last = frame.saturating_sub(std::mem::replace(&mut gpu.presented_frame, frame)).min(60) as u32;
            let mut shown = [None, None];
            for (index, screen) in [zakuro_common::Screen::Top, zakuro_common::Screen::Bottom].into_iter().enumerate() {
                let Some(area) = areas[index] else { continue };
                let image = match screen_ref(gpu, guest, screen, black) {
                    Some(found) => zakuro_gpu::PanelImage::Gpu(found),
                    None => zakuro_gpu::PanelImage::Pixels(screen_pixels(gpu, guest, screen, black), screen.width(), screen.height()),
                };
                shown[index] = Some((image, area));
            }
            gpu.present_panel(shown, cursor, overlays, smooth, interpolate, ticks_since_last);
            end_present(turn);
        });
    }

    pub fn present_again(&mut self) {
        let turn = self.begin_present(true);
        self.gpu_work(&[], move |gpu, _, _| {
            gpu.present_again(None);
            end_present(turn);
        });
    }

    fn begin_present(&self, first_of_the_tick: bool) -> Option<PresentTurn> {
        let turn = self.gpu_queue.as_ref().map(|queue| (queue.presents.clone(), queue.waiter.clone()));
        if let Some((presents, waiter)) = &turn {
            count_wait(&PRESENT_WAITED, || waiter.wait(|| presents.load(Ordering::SeqCst) == 0));
            presents.fetch_add(1, Ordering::AcqRel);
        }
        if first_of_the_tick && zakuro_gpu::screen_holds_the_game() {
            let start = std::time::Instant::now();
            zakuro_gpu::wait_until_shown();
            SCREEN_WAITED.fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        turn
    }

    pub fn read_screen(&mut self, screen: zakuro_common::Screen) -> Vec<u8> {
        self.wait_gpu();
        let mut guest = GuestMemory { linear_base: self.kernel.linear_base, memory: &mut self.memory };
        screen_pixels(&mut self.gpu, &mut guest, screen, self.lcd_force_black)
    }

    pub fn status_line(&self) -> String {
        let mut line = format!(
            "frame {} | {} threads | {} modules | {} draws | {} transfers | {} fills | gpu {:.1?}",
            self.frames,
            self.kernel.live_thread_count(),
            self.cro.len(),
            self.gpu.draw_calls,
            self.gpu.transfers,
            self.gpu.fills,
            self.gpu.busy,
        );
        if let Some(library) = &self.recompiled {
            let interpreted = self.interpreted_instructions + library.fallbacks();
            let total = (self.interpreted_instructions + self.recompiled_instructions).max(1);
            line += &format!(" | interpreted {:.2}%, svcs in place {}", interpreted as f64 * 100.0 / total as f64, library.in_place());
        }
        line
    }
}

struct GuestMemory<'a> {
    memory: &'a mut Memory,
    linear_base: u32,
}

impl GpuMemory for GuestMemory<'_> {
    fn read(&mut self, addr: u32, out: &mut [u8]) {
        self.memory.read_bytes_quiet(addr, out);
    }

    fn write(&mut self, addr: u32, data: &[u8]) {
        self.memory.write_bytes_quiet(addr, data);
    }

    fn read_u32(&mut self, addr: u32) -> u32 {
        let mut word = [0u8; 4];
        self.memory.read_bytes_quiet(addr, &mut word);
        u32::from_le_bytes(word)
    }

    fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
        self.slice_mut(addr, len).map(|slice| &*slice)
    }

    fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
        let physical = if (VRAM_VADDR..VRAM_VADDR + VRAM_SIZE).contains(&addr) {
            VRAM_PADDR + (addr - VRAM_VADDR)
        } else if addr >= self.linear_base && addr - self.linear_base < FCRAM_SIZE_NEW3DS {
            FCRAM_PADDR + (addr - self.linear_base)
        } else {
            return None;
        };
        self.memory.phys.host_slice_mut(physical, u32::try_from(len).ok()?)
    }

    fn translate(&self, paddr: u32) -> u32 {
        if (FCRAM_PADDR..FCRAM_PADDR + FCRAM_SIZE_NEW3DS).contains(&paddr) {
            self.linear_base + (paddr - FCRAM_PADDR)
        } else if (VRAM_PADDR..VRAM_PADDR + VRAM_SIZE).contains(&paddr) {
            VRAM_VADDR + (paddr - VRAM_PADDR)
        } else {
            paddr
        }
    }
}

static INTERPRETED: std::sync::Mutex<Option<std::collections::HashMap<u32, u64>>> = std::sync::Mutex::new(None);

fn interpreted_at(address: u32) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("ZAKURO_INTERP_STATS").is_some()) {
        *INTERPRETED.lock().unwrap().get_or_insert_with(Default::default).entry(address).or_default() += 1;
    }
}

impl Drop for System {
    fn drop(&mut self) {
        dual::finish(self);
        if let Some(counts) = INTERPRETED.lock().unwrap().take() {
            let mut busiest: Vec<_> = counts.into_iter().collect();
            busiest.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            for (address, n) in busiest.into_iter().take(40) {
                log::info!("interpreted {n:9} at {address:08X}");
            }
        }
        self.wait_gpu();
        if let Some(hints) = &mut self.hints {
            hints.save();
        }
    }
}

fn grow(pixels: &[u8], width: u32, scale: u32) -> Vec<u8> {
    let (width, scale) = (width as usize, scale as usize);
    let mut out = Vec::with_capacity(pixels.len() * scale * scale);
    for row in pixels.chunks_exact(width * 4) {
        let mut grown = Vec::with_capacity(row.len() * scale);
        for pixel in row.as_chunks::<4>().0 {
            for _ in 0..scale {
                grown.extend_from_slice(pixel);
            }
        }
        for _ in 0..scale {
            out.extend_from_slice(&grown);
        }
    }
    out
}

fn screen_ref(gpu: &mut Gpu, guest: &mut GuestMemory, screen: zakuro_common::Screen, black: bool) -> Option<zakuro_gpu::ScreenRef> {
    let (width, height) = (screen.width(), screen.height());
    let index = match screen {
        zakuro_common::Screen::Top => 0,
        zakuro_common::Screen::Bottom => 1,
    };
    let config = gpu.framebuffers[index];
    let address = gpu.shown_address(index);
    let format = config.color_format();
    let bpp = format.bytes_per_pixel() as u32;
    let stride = if config.stride == 0 { height * bpp } else { config.stride };
    if black || address == 0 || !stride.is_multiple_of(bpp) || stride < height * bpp {
        return None;
    }
    let base = guest.translate(address);
    let len = (width * stride) as usize;
    let copied = guest.slice(base, len).is_none().then(|| {
        let mut bytes = vec![0u8; len];
        guest.read(base, &mut bytes);
        bytes
    });
    let bytes = match &copied {
        Some(bytes) => bytes.as_slice(),
        None => guest.slice(base, len)?,
    };
    gpu.scaled_screen(base, (height, width), stride / bpp, format, bytes)
}

fn screen_pixels(gpu: &mut Gpu, guest: &mut GuestMemory, screen: zakuro_common::Screen, black: bool) -> Vec<u8> {
    let index = match screen {
        zakuro_common::Screen::Top => 0,
        zakuro_common::Screen::Bottom => 1,
    };
    let config = gpu.framebuffers[index];
    let width = screen.width();
    let height = screen.height();
    let mut out = vec![0u8; (width * height * 4) as usize];

    let address = gpu.shown_address(index);
    if black || address == 0 {
        return out;
    }

    let format = config.color_format();
    let bpp = format.bytes_per_pixel();
    let stride = if config.stride == 0 {
        height * bpp as u32
    } else {
        config.stride
    };

    let base = guest.translate(address);
    let source_len = (stride * width) as usize;
    gpu.sync_memory_for(guest, base, source_len as u32, "sync to show a screen");
    let mut source = vec![0u8; source_len];
    guest.read(base, &mut source);

    for x in 0..width {
        for y in 0..height {
            let offset = (x * stride + (height - 1 - y) * bpp as u32) as usize;
            if offset + bpp > source.len() {
                continue;
            }
            let pixel = format.decode(&source[offset..offset + bpp]);
            let dst = ((y * width + x) * 4) as usize;
            out[dst..dst + 4].copy_from_slice(&pixel);
        }
    }
    out
}

#[derive(Default)]
struct Waiter {
    thread: std::sync::Mutex<Option<std::thread::Thread>>,
    asleep: std::sync::atomic::AtomicBool,
}

impl Waiter {
    fn wait(&self, done: impl Fn() -> bool) {
        self.wait_until(done, None);
    }

    fn wait_until(&self, done: impl Fn() -> bool, until: Option<std::time::Instant>) {
        for _ in 0..16 {
            if done() {
                return;
            }
            std::thread::yield_now();
        }
        *self.thread.lock().unwrap() = Some(std::thread::current());
        self.asleep.store(true, Ordering::SeqCst);
        while !done() {
            let now = std::time::Instant::now();
            if until.is_some_and(|until| now >= until) {
                break;
            }
            let most = std::time::Duration::from_millis(2);
            std::thread::park_timeout(until.map_or(most, |until| (until - now).min(most)));
        }
        self.asleep.store(false, Ordering::SeqCst);
    }

    fn wake(&self) {
        if self.asleep.load(Ordering::SeqCst) {
            if let Some(thread) = self.thread.lock().unwrap().as_ref() {
                thread.unpark();
            }
        }
    }
}

type GpuJob = Box<dyn FnOnce() + Send>;

pub static GPU_WAITED: AtomicU64 = AtomicU64::new(0);
pub static GPU_IDLE_WAITED: AtomicU64 = AtomicU64::new(0);
pub static PRESENT_WAITED: AtomicU64 = AtomicU64::new(0);
pub static SCREEN_WAITED: AtomicU64 = AtomicU64::new(0);

fn count_wait(gpu_waited: &AtomicU64, wait: impl FnOnce()) {
    let (start, held_before) = (std::time::Instant::now(), zakuro_gpu::held_by_panel());
    wait();
    let waited = start.elapsed();
    let for_the_screen = if zakuro_gpu::presents() > 0 { zakuro_gpu::held_by_panel().saturating_sub(held_before).min(waited) } else { std::time::Duration::ZERO };
    gpu_waited.fetch_add((waited - for_the_screen).as_micros() as u64, Ordering::Relaxed);
    SCREEN_WAITED.fetch_add(for_the_screen.as_micros() as u64, Ordering::Relaxed);
}

type PresentTurn = (Arc<AtomicUsize>, Arc<Waiter>);

fn end_present(turn: Option<PresentTurn>) {
    if let Some((presents, waiter)) = turn {
        if presents.fetch_sub(1, Ordering::SeqCst) == 1 {
            waiter.wake();
        }
    }
}

fn count_sync(from: &'static str) {
    static COUNTS: std::sync::Mutex<Vec<(&'static str, u64)>> = std::sync::Mutex::new(Vec::new());
    let mut counts = COUNTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let total = match counts.iter_mut().find(|(name, _)| *name == from) {
        Some((_, count)) => {
            *count += 1;
            *count
        }
        None => {
            counts.push((from, 1));
            1
        }
    };
    if total == 1 || total.is_multiple_of(500) {
        log::info!("gpu syncs so far: {counts:?}");
    }
}

struct GpuQueue {
    jobs: std::sync::mpsc::Sender<GpuJob>,
    pending: Arc<AtomicUsize>,
    done: Arc<std::sync::Mutex<Vec<services::gsp::InterruptId>>>,
    finished: Arc<AtomicUsize>,
    presents: Arc<AtomicUsize>,
    waiter: Arc<Waiter>,
}

struct Shared<T>(T);

unsafe impl<T> Send for Shared<T> {}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel::object::KObject;
    use kernel::thread::ThreadStatus;
    use zakuro_cpu::Bus;

    fn mutex_state(system: &System, handle: u32) -> (Option<ThreadId>, u32) {
        let object = system.kernel.handles.resolve(handle).expect("a mutex handle");
        match system.kernel.objects.get(object) {
            Some(KObject::Mutex(mutex)) => (mutex.owner, mutex.lock_count),
            _ => panic!("not a mutex"),
        }
    }

    fn holder_and_waiter(system: &mut System) -> (ThreadId, ThreadId, u32) {
        let holder = system.kernel.create_thread("holder", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        let waiter = system.kernel.create_thread("waiter", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        system.map_tls_page(holder);
        system.map_tls_page(waiter);
        system.kernel.schedule(&mut system.cpu, 0);
        assert_eq!(system.kernel.current_thread, Some(holder));
        system.cpu.regs[1] = 1;
        kernel::svc::dispatch(system, 0x13);
        let handle = system.cpu.regs[1];
        let wait = |system: &mut System| {
            system.cpu.regs[0] = handle;
            system.cpu.regs[2] = u32::MAX;
            system.cpu.regs[3] = u32::MAX;
            kernel::svc::dispatch(system, 0x24);
        };
        wait(system);
        assert_eq!(mutex_state(system, handle), (Some(holder), 2));
        system.kernel.current_thread = Some(waiter);
        system.kernel.thread_mut(waiter).status = ThreadStatus::Running;
        system.kernel.thread_mut(holder).status = ThreadStatus::Ready;
        wait(system);
        assert_eq!(system.kernel.thread(waiter).status, ThreadStatus::WaitSync);
        system.kernel.current_thread = Some(holder);
        system.kernel.thread_mut(holder).status = ThreadStatus::Running;
        system.kernel.reschedule_pending = false;
        (holder, waiter, handle)
    }

    fn waiter_gets_it(system: &mut System, (holder, waiter, handle): (ThreadId, ThreadId, u32)) {
        assert_eq!(system.kernel.thread(holder).status, ThreadStatus::Dead);
        assert_eq!(mutex_state(system, handle), (None, 0));
        let tick = system.cpu.cycles;
        system.kernel.schedule(&mut system.cpu, tick);
        assert_eq!(system.kernel.current_thread, Some(waiter), "{}", system.kernel.describe_wait(waiter));
        assert!(matches!(system.kernel.thread(waiter).wait_result, Some(WaitResult::Signaled(0))));
        assert_eq!(mutex_state(system, handle), (Some(waiter), 1));
    }

    #[test]
    fn a_cache_flush_svc_tells_the_gpu_what_the_cpu_wrote() {
        let mut system = System::new(Config::default());
        for (number, addr) in [(0x53, 0x1450_0000), (0x54, 0x1460_0000)] {
            let stamp = zakuro_gpu::journal::now();
            (system.cpu.regs[1], system.cpu.regs[2]) = (addr, 0x400);
            kernel::svc::dispatch(&mut system, number);
            assert_eq!(system.cpu.regs[0], 0);
            assert_eq!(zakuro_gpu::journal::written_since(stamp, addr, 0x400).0, zakuro_gpu::journal::Written::Something, "svc 0x{number:02X}");
        }
    }

    #[test]
    fn svc_exit_thread_lets_go_of_the_mutexes() {
        let mut system = System::new(Config::default());
        let threads = holder_and_waiter(&mut system);
        kernel::svc::dispatch(&mut system, 0x09);
        waiter_gets_it(&mut system, threads);
    }

    #[test]
    fn returning_from_the_entry_point_lets_go_of_the_mutexes() {
        let mut system = System::new(Config::default());
        let threads = holder_and_waiter(&mut system);
        system.cpu.regs[15] = THREAD_EXIT_MAGIC;
        assert_eq!(system.step(None), StepOutcome::Ran);
        waiter_gets_it(&mut system, threads);
    }

    #[test]
    fn a_branch_to_unmapped_memory_lets_go_of_the_mutexes() {
        let mut system = System::new(Config::default());
        let threads = holder_and_waiter(&mut system);
        system.cpu.regs[15] = 0x0000_1000;
        assert!(!system.memory.is_executable(0x0000_1000));
        assert_eq!(system.step(None), StepOutcome::Ran);
        waiter_gets_it(&mut system, threads);
    }

    fn one_spinning_thread(system: &mut System) -> ThreadId {
        use memory::{MemoryState, Permission};
        let block = system.memory.phys.allocate(memory::MemoryRegion::Application, 0x1000).unwrap();
        system.memory.map(0x0010_0000, block.addr, 0x1000, Permission::RW | Permission::EXECUTE, MemoryState::Code);
        system.memory.write32(0x0010_0000, 0xEAFF_FFFE);
        let id = system.kernel.create_thread("main", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        system.map_tls_page(id);
        system.kernel.schedule(&mut system.cpu, 0);
        assert_eq!(system.kernel.current_thread, Some(id));
        id
    }

    fn wait_on(system: &mut System, handle: u32) {
        system.cpu.regs[0] = handle;
        system.cpu.regs[2] = u32::MAX;
        system.cpu.regs[3] = u32::MAX;
        kernel::svc::dispatch(system, 0x24);
    }

    fn runs_again(system: &mut System, id: ThreadId) -> u64 {
        for _ in 0..1000 {
            if system.kernel.current_thread == Some(id) && system.kernel.thread(id).status == ThreadStatus::Running {
                return system.cpu.cycles;
            }
            system.step(None);
        }
        panic!("the thread never ran again");
    }

    #[test]
    fn a_wait_the_next_schedule_ends_returns_its_result() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x17);
        let event = system.cpu.regs[1];
        wait_on(&mut system, event);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::WaitSync);
        let object = system.kernel.resolve(event).unwrap();
        system.kernel.signal_event(object);
        system.step(None);
        assert_eq!(system.kernel.current_thread, Some(id));
        assert_eq!(system.cpu.regs[0], 0, "the wait's result, not the handle");
    }

    #[test]
    fn a_request_lets_the_threads_below_run_until_the_reply() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        let below = system.kernel.create_thread("below", 0x0010_0000, 0x0FF0_0000, 0, 0x31, 0);
        system.map_tls_page(below);
        let port = system.kernel.objects.insert(KObject::ClientPort("srv:".into()));
        let handle = system.kernel.handles.create(&mut system.kernel.objects, port, "srv:");
        let buffer = system.kernel.thread(id).tls + 0x80;
        system.memory.write32(buffer, 0x0001_0002);
        system.memory.write32(buffer + 4, 0x20);
        system.cpu.regs[0] = handle;
        let asked = system.cpu.cycles;
        kernel::svc::dispatch(&mut system, 0x32);
        assert_eq!((system.cpu.regs[0], system.memory.read32(buffer + 4)), (0, 0), "answered");
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::Sleeping, "waiting for the reply");

        assert!(runs_again(&mut system, below) < asked + 100, "the thread below runs at once");
        let mut steps = 0;
        while system.kernel.current_thread != Some(id) || system.kernel.thread(id).status != ThreadStatus::Running {
            system.step(None);
            steps += 1;
            assert!(steps < 40_000, "the thread never got its reply");
        }
        let due = asked + kernel::svc::REQUEST_TICKS;
        assert!((due..due + PREEMPT_INTERVAL).contains(&system.cpu.cycles), "replied at {}, due at {due}", system.cpu.cycles);
    }

    #[test]
    fn a_request_with_no_thread_below_keeps_running() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        let port = system.kernel.objects.insert(KObject::ClientPort("srv:".into()));
        let handle = system.kernel.handles.create(&mut system.kernel.objects, port, "srv:");
        let buffer = system.kernel.thread(id).tls + 0x80;
        system.memory.write32(buffer, 0x0001_0002);
        system.memory.write32(buffer + 4, 0x20);
        system.cpu.regs[0] = handle;
        kernel::svc::dispatch(&mut system, 0x32);
        assert_eq!((system.cpu.regs[0], system.memory.read32(buffer + 4)), (0, 0), "answered");
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::Running, "running on");
    }

    const POLLING: [u32; 8] = [
        0xEF00_0028,
        0xE284_4001,
        0xE1A0_0005,
        0xEF00_0014,
        0xE1A0_0006,
        0xE3A0_1000,
        0xEF00_000A,
        0xEAFF_FFF7,
    ];

    const TICKING: [u32; 3] = [
        0xEF00_0028,
        0xE284_4001,
        0xEAFF_FFFC,
    ];

    fn block(at: u32) -> Option<(i32, Option<u32>, u32)> {
        Some(match at {
            0x0010_0000 => (1, Some(0x28), 0x0010_0004),
            0x0010_0004 => (3, Some(0x14), 0x0010_0010),
            0x0010_0010 => (3, Some(0x0A), 0x0010_001C),
            0x0010_001C => (1, None, 0x0010_0000),
            0x0010_0040 => (1, Some(0x28), 0x0010_0044),
            0x0010_0044 => (2, None, 0x0010_0040),
            _ => return None,
        })
    }

    unsafe extern "C" fn polling<const IN_PLACE: bool>(ctx: *mut recomp_abi::Context) {
        unsafe {
            let mut at = (*ctx).r[15];
            loop {
                let Some((size, svc, next)) = block(at) else {
                    (*ctx).exit = recomp_abi::EXIT_UNWIND;
                    return;
                };
                if (*ctx).budget < size {
                    (*ctx).r[15] = at;
                    (*ctx).exit = recomp_abi::EXIT_BUDGET;
                    return;
                }
                (*ctx).budget -= size;
                match at {
                    0x0010_0004 => {
                        (*ctx).r[4] = (*ctx).r[4].wrapping_add(1);
                        (*ctx).r[0] = (*ctx).r[5];
                    }
                    0x0010_0010 => {
                        (*ctx).r[0] = (*ctx).r[6];
                        (*ctx).r[1] = 0;
                    }
                    0x0010_0044 => (*ctx).r[4] = (*ctx).r[4].wrapping_add(1),
                    _ => {}
                }
                if let Some(number) = svc {
                    (*ctx).r[15] = next;
                    if !IN_PLACE {
                        (*ctx).svc = number;
                        (*ctx).exit = recomp_abi::EXIT_SVC;
                        return;
                    }
                    ((*(*ctx).host).svc)(ctx, number);
                    if (*ctx).exit != 0 {
                        return;
                    }
                }
                at = next;
            }
        }
    }

    fn polling_system(in_place: bool, threads: &[(u32, u32, u32)]) -> System {
        use memory::{MemoryState, Permission};
        let mut system = System::new(Config { clock: Some(0), ..Config::default() });
        let block = system.memory.phys.allocate(memory::MemoryRegion::Application, 0x1000).unwrap();
        system.memory.map(0x0010_0000, block.addr, 0x1000, Permission::RW | Permission::EXECUTE, MemoryState::Code);
        for (address, code) in [(0x0010_0000, &POLLING[..]), (0x0010_0040, &TICKING[..])] {
            for (index, word) in code.iter().enumerate() {
                system.memory.write32(address + index as u32 * 4, *word);
            }
        }
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x13);
        let mutex = system.cpu.regs[1];
        for (index, &(entry, sleep, priority)) in threads.iter().enumerate() {
            let stack = 0x0010_0F00 - index as u32 * 0x100;
            let id = system.kernel.create_thread(format!("thread {index}"), entry, stack, 0, priority, 0);
            system.map_tls_page(id);
            let regs = &mut system.kernel.thread_mut(id).context.regs;
            regs[5] = mutex;
            regs[6] = sleep;
        }
        system.kernel.schedule(&mut system.cpu, 0);
        let code: recomp_abi::Code = if in_place { polling::<true> } else { polling::<false> };
        let addresses = [0x0010_0000, 0x0010_0004, 0x0010_0010, 0x0010_001C, 0x0010_0040, 0x0010_0044];
        let entries: &'static [recomp_abi::Entry] = Box::leak(Box::from(addresses.map(|address| recomp_abi::Entry { address, code })));
        let abi = if in_place { recomp_abi::ABI } else { recomp_abi::OLDEST_ABI };
        let linked = unsafe { recompiled::Linked::new(0, abi, entries.as_ptr().cast(), entries.len() as u32, std::ptr::null(), 0) };
        system.recompiled = Some(std::sync::Arc::new(recompiled::Library::linked(&linked).unwrap()));
        system
    }

    #[test]
    fn svcs_run_in_place_leave_the_machine_as_steps_would() {
        if !recompiled::svcs_in_place() {
            eprintln!("ZAKURO_SVC_IN_PLACE=0 has svcs leave the code, nothing to compare");
            return;
        }
        let mut seed = 0x2545_F491u32;
        let mut pick = |choices: &[u32]| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            choices[(seed >> 16) as usize % choices.len()]
        };
        let mut ran_in_place = 0;
        for case in 0..40 {
            let threads: Vec<(u32, u32, u32)> = (0..1 + case % 3)
                .map(|_| {
                    let entry = pick(&[0x0010_0000, 0x0010_0000, 0x0010_0040]);
                    (entry, pick(&[0, 0, 900, 13_000, 50_000, 400_000]), pick(&[0x2F, 0x30, 0x30, 0x31]))
                })
                .collect();
            let mut systems = [polling_system(false, &threads), polling_system(true, &threads)];
            for system in &mut systems {
                for _ in 0..6 {
                    assert_eq!(system.run_frame(), FrameOutcome::Completed);
                }
            }
            let [steps, in_place] = &mut systems;
            assert_eq!(in_place.cpu.cycles, steps.cpu.cycles, "{threads:x?}");
            assert_eq!(in_place.history, steps.history, "{threads:x?}");
            assert_eq!(in_place.cpu.regs, steps.cpu.regs, "{threads:x?}");
            assert_eq!(format!("{:?}", in_place.kernel.threads), format!("{:?}", steps.kernel.threads), "{threads:x?} ends elsewhere");
            let rounds = steps.kernel.threads.iter().map(|thread| thread.context.regs[4]).chain([steps.cpu.regs[4]]);
            assert!(rounds.max().unwrap() > 100, "{threads:x?} went round");
            assert_eq!(steps.recompiled.as_ref().unwrap().in_place(), 0);
            ran_in_place += in_place.recompiled.as_ref().unwrap().in_place();
        }
        assert!(ran_in_place > 100_000, "{ran_in_place} svcs ran in place");
    }

    #[test]
    fn a_timer_fires_at_its_tick() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        system.cpu.regs[1] = 2;
        kernel::svc::dispatch(&mut system, 0x1A);
        let timer = system.cpu.regs[1];
        system.cpu.regs[0] = timer;
        system.cpu.regs[2] = 1_000_000;
        system.cpu.regs[3] = 0;
        system.cpu.regs[1] = 1_000_000;
        system.cpu.regs[4] = 0;
        kernel::svc::dispatch(&mut system, 0x1B);
        let period = kernel::thread::nanos_to_ticks(1_000_000);

        wait_on(&mut system, timer);
        let woke = runs_again(&mut system, id);
        assert!((period..period + PREEMPT_INTERVAL).contains(&woke), "woke at {woke}, due at {period}");
        assert_eq!(system.cpu.regs[0], 0);

        wait_on(&mut system, timer);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::WaitSync, "the pulse is gone");
        let woke = runs_again(&mut system, id);
        assert!((2 * period..2 * period + PREEMPT_INTERVAL).contains(&woke), "woke at {woke}, due at {}", 2 * period);
    }

    fn pulse_timer(system: &mut System) -> u32 {
        system.cpu.regs[1] = 2;
        kernel::svc::dispatch(system, 0x1A);
        let timer = system.cpu.regs[1];
        system.cpu.regs[0] = timer;
        system.cpu.regs[2] = 1_000_000;
        system.cpu.regs[3] = 0;
        system.cpu.regs[1] = 1_000_000;
        system.cpu.regs[4] = 0;
        kernel::svc::dispatch(system, 0x1B);
        timer
    }

    #[test]
    fn a_pulse_timer_wakes_every_waiter_then_clears() {
        let mut system = System::new(Config::default());
        let first = one_spinning_thread(&mut system);
        let second = system.kernel.create_thread("second", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        system.map_tls_page(second);
        let timer = pulse_timer(&mut system);
        let period = kernel::thread::nanos_to_ticks(1_000_000);
        for id in [first, second] {
            system.kernel.current_thread = Some(id);
            system.kernel.thread_mut(id).status = ThreadStatus::Running;
            wait_on(&mut system, timer);
            assert_eq!(system.kernel.thread(id).status, ThreadStatus::WaitSync);
        }
        system.kernel.current_thread = None;
        while system.cpu.cycles < period {
            system.step(None);
        }
        system.step(None);
        for id in [first, second] {
            assert_ne!(system.kernel.thread(id).status, ThreadStatus::WaitSync, "thread {id} woke");
        }

        system.cpu.cycles = 2 * period + 10;
        system.kernel.current_thread = Some(first);
        system.kernel.thread_mut(first).status = ThreadStatus::Running;
        wait_on(&mut system, timer);
        assert_eq!(system.kernel.thread(first).status, ThreadStatus::WaitSync, "the fire nothing waited for is lost");
    }

    #[test]
    fn cancelling_a_timer_due_keeps_its_fire() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x1A);
        let timer = system.cpu.regs[1];
        system.cpu.regs[0] = timer;
        system.cpu.regs[2] = 1_000_000;
        system.cpu.regs[3] = 0;
        system.cpu.regs[1] = 0;
        system.cpu.regs[4] = 0;
        kernel::svc::dispatch(&mut system, 0x1B);
        let other = system.kernel.create_thread("other", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        system.map_tls_page(other);
        wait_on(&mut system, timer);
        system.cpu.cycles = kernel::thread::nanos_to_ticks(1_000_000) + 100;
        system.kernel.current_thread = Some(other);
        system.kernel.thread_mut(other).status = ThreadStatus::Running;
        system.cpu.regs[0] = timer;
        kernel::svc::dispatch(&mut system, 0x1C);
        let tick = system.cpu.cycles;
        system.kernel.schedule(&mut system.cpu, tick);
        assert_ne!(system.kernel.thread(id).status, ThreadStatus::WaitSync, "the waiter woke");
    }

    #[test]
    fn closing_what_a_thread_waits_on_keeps_it_waiting() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x17);
        let event = system.cpu.regs[1];
        let object = system.kernel.resolve(event).unwrap();
        system.cpu.regs[0] = event;
        system.cpu.regs[2] = 1_000_000;
        system.cpu.regs[3] = 0;
        kernel::svc::dispatch(&mut system, 0x24);
        let other = system.kernel.create_thread("other", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        system.map_tls_page(other);
        system.kernel.current_thread = Some(other);
        system.kernel.thread_mut(other).status = ThreadStatus::Running;
        system.cpu.regs[0] = event;
        kernel::svc::dispatch(&mut system, 0x23);
        let tick = system.cpu.cycles;
        system.kernel.schedule(&mut system.cpu, tick);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::WaitSync, "not woken as if signalled");
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x17);
        assert_ne!(system.kernel.resolve(system.cpu.regs[1]), Some(object));

        let late = kernel::thread::nanos_to_ticks(1_000_000) + 1;
        system.kernel.schedule(&mut system.cpu, late);
        assert!(matches!(system.kernel.thread(id).wait_result, Some(kernel::thread::WaitResult::TimedOut)));
        assert!(system.kernel.objects.get(object).is_none(), "gone after the wait");
    }

    #[test]
    fn a_pulse_event_does_not_stay_signalled() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        system.cpu.regs[1] = 2;
        kernel::svc::dispatch(&mut system, 0x17);
        let event = system.cpu.regs[1];
        wait_on(&mut system, event);
        let object = system.kernel.resolve(event).unwrap();
        system.kernel.signal_event(object);
        runs_again(&mut system, id);
        wait_on(&mut system, event);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::WaitSync);
    }

    #[test]
    fn an_arbiter_timeout_is_64_bits() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        kernel::svc::dispatch(&mut system, 0x21);
        let arbiter = system.cpu.regs[1];
        let address = system.kernel.thread(id).tls + 0x100;
        system.memory.write32(address, 0);
        for (low, high, wakes) in [(u32::MAX, u32::MAX, false), (0x2A05_F200, 1, true)] {
            system.kernel.thread_mut(id).status = ThreadStatus::Running;
            system.cpu.regs[0] = arbiter;
            system.cpu.regs[1] = address;
            system.cpu.regs[2] = 3;
            system.cpu.regs[3] = 1;
            system.cpu.regs[4] = low;
            system.cpu.regs[5] = high;
            kernel::svc::dispatch(&mut system, 0x22);
            let wakeup = system.kernel.thread(id).wakeup_at;
            assert_eq!(wakeup.is_some(), wakes);
            if wakes {
                let five = kernel::thread::nanos_to_ticks(5_000_000_000);
                assert!(wakeup.unwrap() >= five, "{wakeup:?}");
            }
        }
    }

    #[test]
    fn an_arbiter_signal_wakes_only_threads_still_waiting() {
        let mut system = System::new(Config::default());
        let ended = system.kernel.create_thread("ended", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        let signaller = system.kernel.create_thread("signaller", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        let parked = system.kernel.create_thread("parked", 0x0010_0000, 0x0FE0_0000, 0, 0x30, 0);
        for id in [ended, signaller, parked] {
            system.map_tls_page(id);
        }
        system.kernel.schedule(&mut system.cpu, 0);
        assert_eq!(system.kernel.current_thread, Some(ended));
        kernel::svc::dispatch(&mut system, 0x21);
        let arbiter = system.cpu.regs[1];
        let address = system.kernel.thread(ended).tls + 0x100;
        system.memory.write32(address, 0);
        let arbitrate = |system: &mut System, who: ThreadId, kind: u32| {
            system.kernel.current_thread = Some(who);
            system.kernel.thread_mut(who).status = ThreadStatus::Running;
            system.cpu.regs[0] = arbiter;
            system.cpu.regs[1] = address;
            system.cpu.regs[2] = kind;
            system.cpu.regs[3] = 1;
            system.cpu.regs[4] = 1000;
            kernel::svc::dispatch(system, 0x22);
        };
        arbitrate(&mut system, ended, 3);
        system.kernel.current_thread = None;
        system.kernel.schedule(&mut system.cpu, 1_000_000);
        assert!(matches!(system.kernel.thread(ended).wait_result, Some(WaitResult::TimedOut)));
        system.kernel.current_thread = Some(ended);
        system.kernel.thread_mut(ended).status = ThreadStatus::Running;
        kernel::svc::dispatch(&mut system, 0x09);
        arbitrate(&mut system, parked, 1);
        assert_eq!(system.kernel.thread(parked).status, ThreadStatus::WaitArbiter);
        arbitrate(&mut system, signaller, 0);
        assert_eq!(system.kernel.thread(ended).status, ThreadStatus::Dead);
        assert_eq!(system.kernel.thread(parked).status, ThreadStatus::Ready);
    }

    #[test]
    fn an_arbiter_signal_wakes_the_highest_priority_first() {
        let mut system = System::new(Config::default());
        let low = system.kernel.create_thread("low", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        let high = system.kernel.create_thread("high", 0x0010_0000, 0x0FF0_0000, 0, 0x20, 0);
        let signaller = system.kernel.create_thread("signaller", 0x0010_0000, 0x0FE0_0000, 0, 0x3F, 0);
        for id in [low, high, signaller] {
            system.map_tls_page(id);
        }
        system.kernel.schedule(&mut system.cpu, 0);
        kernel::svc::dispatch(&mut system, 0x21);
        let arbiter = system.cpu.regs[1];
        let address = system.kernel.thread(low).tls + 0x100;
        system.memory.write32(address, 0);
        let arbitrate = |system: &mut System, who: ThreadId, kind: u32| {
            system.kernel.current_thread = Some(who);
            system.kernel.thread_mut(who).status = ThreadStatus::Running;
            system.cpu.regs[..4].copy_from_slice(&[arbiter, address, kind, 1]);
            kernel::svc::dispatch(system, 0x22);
        };
        arbitrate(&mut system, low, 1);
        arbitrate(&mut system, high, 1);
        arbitrate(&mut system, signaller, 0);
        assert_eq!(system.kernel.thread(high).status, ThreadStatus::Ready);
        assert_eq!(system.kernel.thread(low).status, ThreadStatus::WaitArbiter);
        arbitrate(&mut system, signaller, 0);
        assert_eq!(system.kernel.thread(low).status, ThreadStatus::Ready);
        let before = system.cpu.cycles;
        arbitrate(&mut system, signaller, 0);
        assert_eq!(system.cpu.cycles - before, 1614);
    }

    #[test]
    fn a_negative_sleep_returns_at_once() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        system.cpu.regs[0] = u32::MAX;
        system.cpu.regs[1] = u32::MAX;
        kernel::svc::dispatch(&mut system, 0x0A);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::Running);
    }

    #[test]
    fn timed_out_arbiter_waits_leave_one_entry_a_thread() {
        let mut system = System::new(Config::default());
        let waiter = system.kernel.create_thread("waiter", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        system.map_tls_page(waiter);
        system.kernel.schedule(&mut system.cpu, 0);
        kernel::svc::dispatch(&mut system, 0x21);
        let arbiter = system.cpu.regs[1];
        let address = system.kernel.thread(waiter).tls + 0x100;
        system.memory.write32(address, 0);
        for round in 1..=50 {
            system.kernel.current_thread = Some(waiter);
            system.kernel.thread_mut(waiter).status = ThreadStatus::Running;
            system.cpu.regs[..5].copy_from_slice(&[arbiter, address, 3, 1, 1000]);
            kernel::svc::dispatch(&mut system, 0x22);
            system.kernel.current_thread = None;
            system.kernel.schedule(&mut system.cpu, round * 1_000_000);
        }
        let Some(KObject::AddressArbiter(arbiter)) = system.kernel.resolve(arbiter).and_then(|object| system.kernel.objects.get(object)) else {
            panic!("no arbiter");
        };
        assert_eq!(arbiter.waiters.len(), 1);
    }
}
