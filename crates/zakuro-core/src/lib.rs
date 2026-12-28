pub mod camera;
pub mod clip;
pub mod rewind;
pub mod cheats;
pub mod enhancements;
mod found;
pub mod cro;
pub mod download_play;
pub mod hints;
pub mod idle;
mod interp_qa;
pub mod spin;
pub mod kernel;
pub mod loader;
pub mod memory;
pub mod microphone;
pub mod mods;
pub mod replay;
pub mod room;
mod run_ahead;
pub mod recompiled;
pub mod services;
pub mod state;

use std::collections::{BTreeMap, BTreeSet};

use zakuro_common::memory_map::*;
use zakuro_common::ConsoleModel;
use zakuro_cpu::{Cpu, Exit};
use zakuro_fs::Title;
use zakuro_gpu::format::ColorFormat;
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
    pub slider_3d: f32,
    pub recompiled: Option<std::path::PathBuf>,
    pub require_recompiled: bool,
    pub linked: Option<recompiled::Linked>,
    pub find_recompiled: bool,
    pub data_dir: Option<std::path::PathBuf>,
    pub hardware_renderer: bool,
    pub texture_packs: bool,
    pub update: Option<std::path::PathBuf>,
    pub dlc: Vec<std::path::PathBuf>,
    pub enhancements: std::collections::BTreeMap<u64, Vec<String>>,
    pub resolution: u32,
    pub device: Option<std::sync::Arc<zakuro_gpu::SharedDevice>>,
    pub clock: Option<u64>,
    pub interpolate: bool,
    pub username: String,
    pub console_id: u64,
    pub dlp_child: Option<std::path::PathBuf>,
    pub wireless_reboot: Option<[u8; 16]>,
    pub skip_idle_loops: bool,
    pub request_wait_idle: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            model: ConsoleModel::Old3ds,
            new3ds: false,
            region: services::cfg::REGION_USA,
            language: services::cfg::LANGUAGE_ENGLISH,
            slider_3d: 0.0,
            recompiled: None,
            require_recompiled: false,
            linked: None,
            find_recompiled: false,
            data_dir: None,
            hardware_renderer: false,
            texture_packs: true,
            update: None,
            dlc: Vec::new(),
            enhancements: std::collections::BTreeMap::new(),
            resolution: 1,
            device: None,
            clock: None,
            interpolate: false,
            username: "Zakuro".into(),
            console_id: 0x5A4B_0000_0000_0001,
            dlp_child: None,
            wireless_reboot: None,
            skip_idle_loops: true,
            request_wait_idle: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameOutcome {
    Completed,
    Exited,
    Faulted,
}

pub type Screen = (std::sync::Arc<Vec<u8>>, u32, u32);

#[derive(Default)]
struct Pacing {
    refreshes: u64,
    new_at: u64,
    last: Option<zakuro_gpu::ScreenRef>,
    matches: Option<zakuro_gpu::Matches>,
    between: bool,
    shown: u64,
    rough: u64,
    off_beat: u64,
    put_up: Option<(zakuro_gpu::ScreenRef, bool)>,
}

fn is_new<T: PartialEq>(last: &mut Option<T>, now: T) -> bool {
    let new = last.as_ref() != Some(&now);
    if new {
        *last = Some(now);
    }
    new
}

pub struct System {
    pub cpu: Cpu,
    pub memory: Memory,
    pub kernel: Kernel,
    pub services: ServiceState,
    pub gpu: Gpu,
    pub renderer: Box<dyn Renderer>,
    pub title: Option<Title>,
    pub dlc: Vec<zakuro_fs::Dlc>,
    pub cheats: Vec<cheats::Cheat>,
    pub config: Config,
    grown: [Option<(Vec<u8>, ColorFormat, Screen)>; 3],

    pub exited: bool,
    pub broke: bool,
    pub debug_output: String,
    pub unimplemented_svcs: BTreeSet<u32>,
    pub services_seen: BTreeSet<String>,
    pub lcd_force_black: bool,
    showing: [Option<zakuro_gpu::ScreenRef>; 3],
    pacing: Pacing,
    pub cro: cro::CroManager,
    pub camera: Option<Box<dyn camera::Camera>>,
    pub microphone: Option<Box<dyn microphone::Microphone>>,
    pub room: Option<room::Link>,
    pub fatal_errors: Vec<String>,
    undefined_seen: BTreeMap<u32, u32>,
    pub prefetch_aborts: BTreeMap<u32, u32>,
    history: [u32; HISTORY_LENGTH],
    history_index: usize,
    state_size: usize,
    state_parts: [std::time::Duration; 3],
    pub frames: u64,
    pub(crate) boot_clock: u64,
    next_frame_boundary: u64,
    guest_refresh_rate: u32,
    clip: Option<Box<clip::Session>>,
    rewind: Option<Box<rewind::Rewind>>,
    save_window: rewind::Saving,
    prediction: Option<Box<run_ahead::Prediction>>,
    prediction_aborted: bool,
    next_audio_frame: u64,
    next_preempt: u64,

    pub profile: Option<BTreeMap<(ThreadId, u32), u64>>,
    profile_skip: u32,

    pub idle: idle::IdleLoops,
    pub spin: spin::SpinLoops,

    pub recompiled: Option<recompiled::Library>,
    pub hints: Option<hints::Hints>,
    pub interpreted_instructions: u64,
    pub recompiled_instructions: u64,
}

pub const CYCLES_PER_FRAME: u64 = 4_481_136;

pub const CYCLES_PER_AUDIO_FRAME: u64 = 160 * 8192;
pub const AUDIO_SAMPLE_RATE: f64 = kernel::thread::CPU_CLOCK_HZ as f64 / 8192.0;

pub const PREEMPT_INTERVAL: u64 = 8192;

const HISTORY_LENGTH: usize = 64;
const _: () = assert!(HISTORY_LENGTH <= recomp_abi::TRAIL);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    Ran,
    Exited,
    Faulted,
}

pub static GAME_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub static DISTINCT_PICTURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl System {
    pub fn new(config: Config) -> System {
        let boot_clock = config.clock.unwrap_or_else(memory::config::host_clock);
        let idle = idle::IdleLoops::new(config.skip_idle_loops);
        let spin = spin::SpinLoops::new(config.skip_idle_loops);
        let app_bytes = 64 * 1024 * 1024;
        let mut services = ServiceState::default();
        if let Some(dir) = &config.data_dir {
            services.fs.user_dir = dir.join("user");
        }
        System {
            cpu: Cpu::new(),
            memory: Memory::new(config.new3ds, app_bytes),
            grown: [None, None, None],
            kernel: Kernel::new(0, memory::MemoryRegion::Application, linear_heap_base(0)),
            services,
            gpu: Gpu::new(),
            renderer: Box::new(SoftwareRenderer::default()),
            title: None,
            dlc: Vec::new(),
            cheats: Vec::new(),
            config,
            exited: false,
            broke: false,
            debug_output: String::new(),
            unimplemented_svcs: BTreeSet::new(),
            services_seen: BTreeSet::new(),
            lcd_force_black: false,
            showing: [None, None, None],
            pacing: Pacing::default(),
            cro: cro::CroManager::default(),
            camera: None,
            microphone: None,
            room: None,
            fatal_errors: Vec::new(),
            undefined_seen: BTreeMap::new(),
            prefetch_aborts: BTreeMap::new(),
            history: [0; HISTORY_LENGTH],
            history_index: 0,
            state_size: 0,
            state_parts: Default::default(),
            frames: 0,
            boot_clock,
            next_frame_boundary: CYCLES_PER_FRAME,
            guest_refresh_rate: 60,
            clip: None,
            rewind: None,
            save_window: rewind::Saving::new(services::host_archive::writes()),
            prediction: None,
            prediction_aborted: false,
            next_audio_frame: CYCLES_PER_AUDIO_FRAME,
            next_preempt: PREEMPT_INTERVAL,
            profile: None,
            profile_skip: 0,
            idle,
            spin,
            recompiled: None,
            hints: None,
            interpreted_instructions: 0,
            recompiled_instructions: 0,
        }
    }

    pub fn map_tls_page(&mut self, thread: ThreadId) {
        let tls = self.kernel.thread(thread).tls;
        let page = tls & !PAGE_MASK;
        if self.memory.mapping_at(page).is_some() {
            self.memory.write_bytes(tls, &[0; TLS_ENTRY_SIZE as usize]);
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

    pub fn set_guest_refresh_rate(&mut self, hz: u32) {
        let hz = if hz == 120 { 120 } else { 60 };
        if self.guest_refresh_rate != hz {
            self.guest_refresh_rate = hz;
            self.next_frame_boundary = self.cpu.cycles + self.guest_frame_cycles();
        }
    }

    pub fn guest_refresh_rate(&self) -> u32 {
        self.guest_refresh_rate
    }

    pub fn guest_frame_cycles(&self) -> u64 {
        CYCLES_PER_FRAME * 60 / u64::from(self.guest_refresh_rate)
    }

    pub fn run_frame(&mut self) -> FrameOutcome {
        let input = self.services.hid.input;
        self.idle_interrupted(false);
        services::hid::update(self, input);
        cheats::run(self);
        if let Some(library) = &mut self.recompiled {
            library.guard_mods(&self.memory);
        }
        let deadline = self.next_frame_boundary;
        while self.cpu.cycles < deadline {
            match self.step(Some(deadline)) {
                StepOutcome::Ran => {}
                StepOutcome::Exited => return FrameOutcome::Exited,
                StepOutcome::Faulted => return FrameOutcome::Faulted,
            }
        }
        self.next_frame_boundary = self.cpu.cycles + self.guest_frame_cycles();
        self.end_frame();
        FrameOutcome::Completed
    }

    pub fn step(&mut self, deadline: Option<u64>) -> StepOutcome {
        if self.exited {
            return StepOutcome::Exited;
        }
        if self.broke {
            return StepOutcome::Faulted;
        }

        if self.cpu.cycles >= self.next_frame_boundary {
            self.next_frame_boundary = self.cpu.cycles + self.guest_frame_cycles();
            self.end_frame();
        }
        if self.cpu.cycles >= self.next_audio_frame {
            self.next_audio_frame = self.cpu.cycles + CYCLES_PER_AUDIO_FRAME;
            self.audio_frame();
        }

        if self.kernel.reschedule_pending || self.kernel.current_thread.is_none() {
            self.reschedule();
        }

        if self.kernel.current_thread.is_none() {
            let mut limit = deadline.unwrap_or(self.next_frame_boundary).min(self.next_frame_boundary);
            if self.services.dsp.running {
                limit = limit.min(self.next_audio_frame);
            }
            match self.kernel.next_event() {
                Some(tick) if tick > self.cpu.cycles => self.cpu.cycles = tick.min(limit),
                _ => self.cpu.cycles = limit,
            }
            self.kernel.reschedule_pending = true;
            return StepOutcome::Ran;
        }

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
                self.ran_recompiled();
                exit
            }
            None => {
                if let Some(until) = self.idle.due(self.cpu.cycles).then(|| self.idle_until(deadline)).flatten() {
                    self.cpu.cycles = until;
                    self.kernel.reschedule_pending = true;
                    return StepOutcome::Ran;
                }
                self.interpreted_instructions += 1;
                let (pc, thumb) = (self.cpu.regs[15], self.cpu.cpsr.thumb);
                if let (Some(hints), Some(library)) = (&mut self.hints, &self.recompiled) {
                    if !hints.interpreting() && !library.has_code(pc | thumb as u32) {
                        hints.interpreted(pc, thumb);
                    }
                }
                if let Some(library) = self.recompiled.as_mut().filter(|_| option_env!("ZAKURO_QA_TRACE").is_some()) {
                    if library.qa.is_some() {
                        let has_code = library.has_code(pc | thumb as u32);
                        if let Some(qa) = &mut library.qa {
                            qa.record(pc, thumb, has_code);
                        }
                    }
                }
                self.sync_gpu_for_cpu();
                let exit = self.cpu.step(&mut self.memory);
                self.memory.clear_gpu_sync();
                exit
            }
        };
        if exit.is_some() {
            self.idle_interrupted(true);
        }
        match exit {
            None => {}
            Some(Exit::Supervisor(number)) => kernel::svc::dispatch(self, number),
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
        let _ = pc;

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
        let library = self.recompiled.as_ref()?;
        if !library.has_code(self.cpu.regs[15] | self.cpu.cpsr.thumb as u32) {
            return None;
        }
        let Some((budget, event, limit)) = self.recompiled_budget(deadline) else {
            return Some(None);
        };
        let library = self.recompiled.take()?;
        self.sync_gpu_for_cpu();
        let (ran, stop, event) = library.run(self, budget, deadline, event, limit);
        self.memory.clear_gpu_sync();
        self.recompiled = Some(library);
        self.recompiled_instructions += ran;
        if event.is_some_and(|tick| self.cpu.cycles >= tick) {
            self.kernel.reschedule_pending = true;
        }
        if (ran == 0 && matches!(stop, recompiled::Stop::Left)) || matches!(stop, recompiled::Stop::Declined) {
            if let Some(hints) = &mut self.hints {
                hints.library_declined();
            }
            return None;
        }
        Some(match stop {
            recompiled::Stop::Svc(number) => Some(Exit::Supervisor(number)),
            recompiled::Stop::Exit(exit) => Some(exit),
            recompiled::Stop::Left | recompiled::Stop::Declined => None,
        })
    }

    fn recompiled_budget(&mut self, deadline: Option<u64>) -> Option<(u64, Option<u64>, u64)> {
        let mut limit = self.next_frame_boundary.min(self.next_audio_frame);
        let event = self.kernel.next_event();
        if let Some(tick) = event {
            if tick <= self.cpu.cycles {
                self.kernel.reschedule_pending = true;
                return None;
            }
            limit = limit.min(tick);
        }
        if self.kernel.others_runnable() {
            limit = limit.min(self.next_preempt);
        }
        if let Some(deadline) = deadline {
            limit = limit.min(deadline);
        }
        Some((limit.saturating_sub(self.cpu.cycles).max(1), event, limit))
    }

    pub(crate) fn svc_in_place(
        &mut self,
        number: u32,
        event: Option<u64>,
        deadline: Option<u64>,
        library: &recompiled::Library,
    ) -> Option<(u64, Option<u64>, u64)> {
        let thread = self.kernel.current_thread;
        let resume = (self.cpu.regs[15], self.cpu.cpsr.thumb);
        self.memory.clear_gpu_sync();
        if event.is_some_and(|tick| self.cpu.cycles >= tick) {
            self.kernel.reschedule_pending = true;
        }
        self.ran_recompiled();
        self.idle_interrupted(true);
        kernel::svc::dispatch(self, number);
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
        let budget = self.recompiled_budget(deadline)?;
        self.sync_gpu_for_cpu();
        Some(budget)
    }

    pub(crate) fn tick_in_place(
        &mut self,
        cycles: u64,
        at: u32,
        event: Option<u64>,
        deadline: Option<u64>,
        limit: u64,
        library: &recompiled::Library,
    ) -> Option<u64> {
        let after = cycles + kernel::svc::SYSTEM_TICK_COST;
        if !self.plain_in_place(after, at, event, deadline, library) {
            return None;
        }
        self.cpu.cycles = cycles;
        self.ran_recompiled();
        self.idle_interrupted(true);
        self.cpu.cycles = after;
        self.preempt_in_place(after);
        self.note_plain(at);
        Some(limit.saturating_sub(after).max(1))
    }

    pub(crate) fn ticks_in_place(&mut self, at: u32, count: u32, last: u64) {
        self.cpu.cycles = last;
        self.ran_recompiled();
        self.idle_interrupted(true);
        self.cpu.cycles = last + kernel::svc::SYSTEM_TICK_COST;
        let count = count as usize;
        let noted = count.min(HISTORY_LENGTH);
        self.history_index = (self.history_index + count - noted) % HISTORY_LENGTH;
        for _ in 0..noted {
            self.note_plain(at);
        }
    }

    pub(crate) fn answered_in_place(&mut self, trail: &[u32; recomp_abi::TRAIL], done: u32, last: u64, after: u64) {
        self.cpu.cycles = last;
        self.ran_recompiled();
        self.idle_interrupted(true);
        self.cpu.cycles = after;
        let done = done as usize;
        let noted = done.min(HISTORY_LENGTH);
        self.history_index = (self.history_index + done - noted) % HISTORY_LENGTH;
        for at in done - noted..done {
            self.note_plain(trail[at % recomp_abi::TRAIL]);
        }
    }

    pub(crate) fn tick_due(&self, event: Option<u64>, deadline: Option<u64>) -> Option<u64> {
        let plain = !self.exited
            && !self.broke
            && !self.kernel.reschedule_pending
            && self.kernel.current_thread.is_some()
            && self.profile.is_none()
            && !log::log_enabled!(log::Level::Trace);
        let first = self.next_preempt.min(self.next_frame_boundary).min(self.next_audio_frame);
        plain.then(|| [event, deadline].into_iter().flatten().fold(first, u64::min))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wait_in_place(
        &mut self,
        cycles: u64,
        at: u32,
        regs: [u32; 5],
        event: Option<u64>,
        deadline: Option<u64>,
        limit: u64,
        library: &recompiled::Library,
    ) -> Option<(u64, u32)> {
        let (pointer, count, wait_all) = (regs[1], regs[2] as usize, regs[3] != 0);
        if count == 0 || count > kernel::WAIT_AT_ONCE || !self.plain_in_place(cycles, at, event, deadline, library) {
            return None;
        }
        let mut handles = [0; kernel::WAIT_AT_ONCE];
        for (i, handle) in handles[..count].iter_mut().enumerate() {
            *handle = self.memory.plain_read32(pointer.wrapping_add(4 * i as u32))?;
        }
        let (objects, index) = self.kernel.satisfied_now(&handles[..count], wait_all, cycles)?;
        let thread = self.kernel.current_thread?;
        self.cpu.cycles = cycles;
        self.ran_recompiled();
        self.idle_interrupted(true);
        if wait_all {
            for &object in &objects[..count] {
                self.kernel.acquire_public(object, thread);
            }
        } else {
            self.kernel.acquire_public(objects[index as usize], thread);
        }
        self.preempt_in_place(cycles);
        self.note_plain(at);
        Some((limit.saturating_sub(cycles).max(1), index))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn release_in_place(
        &mut self,
        cycles: u64,
        at: u32,
        handle: u32,
        event: Option<u64>,
        deadline: Option<u64>,
        limit: u64,
        library: &recompiled::Library,
    ) -> Option<u64> {
        if !self.plain_in_place(cycles, at, event, deadline, library) {
            return None;
        }
        let (object, frees) = self.kernel.quiet_release(handle, cycles)?;
        self.cpu.cycles = cycles;
        self.ran_recompiled();
        self.idle_interrupted(true);
        if let Some(kernel::object::KObject::Mutex(mutex)) = self.kernel.objects.get_mut(object) {
            mutex.lock_count = mutex.lock_count.saturating_sub(1);
            if frees {
                mutex.owner = None;
                self.kernel.all_blocked = false;
            }
        }
        self.preempt_in_place(cycles);
        self.note_plain(at);
        Some(limit.saturating_sub(cycles).max(1))
    }

    fn plain_in_place(&self, after: u64, at: u32, event: Option<u64>, deadline: Option<u64>, library: &recompiled::Library) -> bool {
        let ahead = |tick: u64| after < tick;
        !self.exited
            && !self.broke
            && !self.kernel.reschedule_pending
            && self.kernel.current_thread.is_some()
            && self.profile.is_none()
            && !log::log_enabled!(log::Level::Trace)
            && event.is_none_or(ahead)
            && deadline.is_none_or(ahead)
            && (ahead(self.next_preempt) || self.kernel.quiet_pass(after))
            && ahead(self.next_frame_boundary)
            && ahead(self.next_audio_frame)
            && self.memory.is_executable(at & !1)
            && library.has_code(at)
    }

    fn preempt_in_place(&mut self, after: u64) {
        if after >= self.next_preempt {
            self.next_preempt = after + PREEMPT_INTERVAL;
            self.kernel.all_blocked = false;
        }
    }

    fn note_plain(&mut self, at: u32) {
        self.history[self.history_index] = at;
        self.history_index = (self.history_index + 1) % HISTORY_LENGTH;
    }

    fn reschedule(&mut self) {
        self.kernel.reschedule_pending = false;
        let tick = self.cpu.cycles;
        if self.kernel.schedule(&mut self.cpu, tick) {
            self.idle_interrupted(true);
        }
        self.apply_wait_result();
    }

    fn note(&mut self, pc: u32) {
        self.history[self.history_index] = pc | self.cpu.cpsr.thumb as u32;
        self.history_index = (self.history_index + 1) % HISTORY_LENGTH;
        if self.profile.is_some() {
            self.sample();
        }
    }

    fn ran_recompiled(&mut self) {
        self.idle_outrun();
        if let Some(hints) = &mut self.hints {
            hints.library_ran();
        }
    }

    fn preempt(&mut self) {
        if self.cpu.cycles >= self.next_preempt {
            self.next_preempt = self.cpu.cycles + PREEMPT_INTERVAL;
            self.kernel.reschedule_pending = true;
        }
    }

    fn sync_gpu_for_cpu(&mut self) {
        let gpu = &mut self.gpu as *mut Gpu as *mut ();
        let linear_base = self.kernel.linear_base;
        // SAFETY: the GPU stays where it is, and nothing but the CPU's reads and writes follow the pointer until the sync is cleared
        unsafe { self.memory.set_gpu_sync(memory::GpuSync { gpu, linear_base, sync: sync_for_cpu, sync_write: sync_for_cpu_write }) };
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
        let mut entries: Vec<(String, u32, u64)> =
            profile.iter().map(|(&(thread, pc), &hits)| (self.thread_name(thread), pc, hits)).collect();
        entries.sort_by_key(|&(_, _, hits)| std::cmp::Reverse(hits));
        entries.truncate(count);
        entries
    }

    pub fn profiled_threads(&self) -> Vec<(String, u64)> {
        let Some(profile) = &self.profile else {
            return Vec::new();
        };
        let mut threads: BTreeMap<ThreadId, u64> = BTreeMap::new();
        for (&(thread, _), &hits) in profile {
            *threads.entry(thread).or_insert(0) += hits;
        }
        let mut threads: Vec<(String, u64)> = threads.into_iter().map(|(thread, hits)| (self.thread_name(thread), hits)).collect();
        threads.sort_by_key(|&(_, hits)| std::cmp::Reverse(hits));
        threads
    }

    fn thread_name(&self, id: ThreadId) -> String {
        self.kernel.threads.get(id as usize).map_or_else(|| format!("thread {id}"), |thread| thread.name.clone())
    }

    fn sample(&mut self) {
        self.profile_skip = self.profile_skip.wrapping_add(1);
        if !self.profile_skip.is_multiple_of(61) {
            return;
        }
        let Some(id) = self.kernel.current_thread else {
            return;
        };
        let pc = self.cpu.regs[15];
        if let Some(profile) = &mut self.profile {
            *profile.entry((id, pc)).or_insert(0) += 1;
        }
    }

    fn apply_wait_result(&mut self) {
        let Some(id) = self.kernel.current_thread else {
            return;
        };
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
        self.idle_interrupted(false);
        self.frames += 1;
        if self.frames.is_multiple_of(600) {
            if let Some(library) = &mut self.recompiled {
                let fallbacks = library.fallbacks();
                if let Some(qa) = &mut library.qa {
                    for line in qa.report() {
                        log::info!("{line}");
                    }
                    log::info!(
                        "qa interp totals interpreted={} native={} fallbacks={fallbacks}",
                        self.interpreted_instructions, self.recompiled_instructions
                    );
                }
            }
        }
        if !self.speculating() && self.frames.is_multiple_of(hints::SAVE_EVERY) {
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

        self.renderer.end_frame();

        services::gsp::refresh(self);
        if self.gpu.interpolates() {
            self.pace();
        }

        services::gsp::signal_interrupt(self, services::gsp::InterruptId::Pdc0);
        services::gsp::signal_interrupt(self, services::gsp::InterruptId::Pdc1);
        self.gpu.refresh_done();

    }

    fn pace(&mut self) {
        let pacing = &mut self.pacing;
        pacing.refreshes += 1;
        pacing.between = false;
        let top = self.screen_ref(zakuro_common::Screen::Top, false);
        let pacing = &mut self.pacing;
        if top.is_none() || top == pacing.last {
            if pacing.refreshes - pacing.new_at > 2 {
                self.gpu.set_twins(false);
            }
            return;
        }
        let gap = pacing.refreshes - pacing.new_at;
        pacing.new_at = pacing.refreshes;
        pacing.last = top;
        let matches = self.gpu.frame_done();
        let pacing = &mut self.pacing;
        pacing.matches = matches;
        pacing.between = gap == 2 && matches.is_some_and(|matches| matches.smooth());
        pacing.shown += pacing.between as u64;
        pacing.rough += (gap == 2 && !pacing.between) as u64;
        pacing.off_beat += (gap != 2) as u64;
        self.gpu.set_twins(gap == 2);
    }

    pub fn set_interpolation(&mut self, on: bool) -> bool {
        self.pacing = Pacing::default();
        self.gpu.set_interpolation(on)
    }

    pub fn interpolation_matches(&self) -> Option<zakuro_gpu::Matches> {
        self.pacing.matches
    }

    pub fn interpolation_counts(&self) -> (u64, u64, u64) {
        (self.pacing.shown, self.pacing.rough, self.pacing.off_beat)
    }

    pub fn shows_between(&self) -> bool {
        self.pacing.between
    }

    fn audio_frame(&mut self) {
        self.idle_interrupted(false);
        if self.services.dsp.running {
            services::dsp::advance(self);
            services::dsp::signal_semaphore(self);
        }
        services::ir_rst::tick(self);
        services::ir::tick(self);
        services::cam::tick(self);
        services::mic::tick(self);
        services::uds::tick(self);
        services::dlp::tick(self);
    }

    pub fn take_audio(&mut self) -> Vec<[i16; 2]> {
        let output = &mut self.services.dsp.output;
        let length = output.len();
        std::mem::replace(output, Vec::with_capacity(length))
    }

    pub fn swap_audio(&mut self, out: &mut Vec<[i16; 2]>) {
        out.clear();
        std::mem::swap(out, &mut self.services.dsp.output);
    }

    pub fn keyboard_request(&self) -> Option<&services::keyboard::Request> {
        services::keyboard::request(self)
    }

    pub fn answer_keyboard(&mut self, text: &str, button: usize) {
        if !self.clip_takes_answer(text, button) {
            return;
        }
        services::keyboard::answer(self, text, button);
    }

    pub fn set_input(&mut self, input: InputState) {
        self.services.hid.input = input;
    }

    pub fn gpu_read_register(&mut self, offset: u32) -> u32 {
        self.gpu.read_external(offset)
    }

    pub fn gpu_write_register(&mut self, offset: u32, value: u32) {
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
        if screen == 0 {
            if let Some(prediction) = self.prediction.as_mut() {
                prediction.swaps += 1;
            } else {
                GAME_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        self.gpu
            .set_framebuffer(screen, active, left, right, stride, format);
    }

    pub fn submit_command_list(&mut self, paddr: u32, size: u32) {
        let _timed = zakuro_gpu::timed(0);
        let linear_base = self.kernel.linear_base;
        let mut guest = GuestMemory {
            writes: 0,
            linear_base,
            memory: &mut self.memory,
        };
        self.gpu
            .process_command_list(&mut guest, self.renderer.as_mut(), paddr, size);
    }

    pub fn sync_gpu(&mut self, addr: u32, len: u32) {
        let linear_base = self.kernel.linear_base;
        let mut guest = GuestMemory {
            writes: 0,
            linear_base,
            memory: &mut self.memory,
        };
        self.gpu.sync_memory(&mut guest, addr, len);
    }

    pub fn write_from_service(&mut self, addr: u32, data: &[u8]) {
        if !data.is_empty() {
            self.sync_gpu(addr, data.len() as u32);
        }
        self.memory.write_bytes(addr, data);
    }

    pub fn memory_fill(&mut self, start: u32, end: u32, value: u32, width: u32) {
        let linear_base = self.kernel.linear_base;
        let mut guest = GuestMemory {
            writes: 0,
            linear_base,
            memory: &mut self.memory,
        };
        self.gpu.memory_fill(&mut guest, start, end, value, width);
    }

    pub fn display_transfer(
        &mut self,
        input: u32,
        output: u32,
        input_dimensions: u32,
        output_dimensions: u32,
        flags: u32,
    ) {
        let linear_base = self.kernel.linear_base;
        let mut guest = GuestMemory {
            writes: 0,
            linear_base,
            memory: &mut self.memory,
        };
        self.gpu.display_transfer(
            &mut guest,
            input,
            output,
            input_dimensions,
            output_dimensions,
            flags,
        );
    }

    pub fn texture_copy(
        &mut self,
        input: u32,
        output: u32,
        size: u32,
        input_gap: u32,
        output_gap: u32,
    ) {
        let linear_base = self.kernel.linear_base;
        let mut guest = GuestMemory {
            writes: 0,
            linear_base,
            memory: &mut self.memory,
        };
        self.gpu
            .texture_copy(&mut guest, input, output, size, input_gap, output_gap);
    }

    pub fn display_capture_info(&mut self) -> [u32; 9] {
        self.gpu.right_eye_captured();
        let top = self.gpu.framebuffers[0];
        let bottom = self.gpu.framebuffers[1];
        let address = |paddr: u32| if paddr == 0 { 0 } else { services::gsp::physical_to_virtual(self, paddr) };
        [
            address(top.address_left()),
            address(top.address_right()),
            top.format,
            top.stride,
            address(bottom.address_left()),
            address(bottom.address_right()),
            bottom.format,
            bottom.stride,
            0,
        ]
    }

    pub fn read_screen_scaled(&mut self, screen: zakuro_common::Screen) -> Screen {
        self.read_scaled(screen, false)
    }

    pub fn read_right_eye_scaled(&mut self) -> Option<Screen> {
        self.draws_in_3d().then(|| self.read_scaled(zakuro_common::Screen::Top, true))
    }

    fn read_scaled(&mut self, screen: zakuro_common::Screen, right: bool) -> Screen {
        let (width, height) = (screen.width(), screen.height());
        let scale = self.gpu.scale();
        if let Some(scaled) = self.scaled_screen(screen, right) {
            return scaled;
        }
        let (source, stride, format) = self.screen_source(screen, right);
        let index = if right { 2 } else { screen as usize };
        if let Some((_, _, kept)) = self.grown[index].as_ref().filter(|(last, as_format, kept)| *last == source && *as_format == format && kept.1 == width * scale) {
            return kept.clone();
        }
        let mut native = vec![0u8; (width * height * 4) as usize];
        upright(&mut native, &source, stride, format, width, height);
        let picture = if scale == 1 { native } else { grow(&native, width, scale) };
        let picture: Screen = (std::sync::Arc::new(picture), width * scale, height * scale);
        self.grown[index] = Some((source, format, picture.clone()));
        picture
    }

    pub fn draws_in_3d(&self) -> bool {
        let config = self.gpu.framebuffers[0];
        config.format & 0x60 == 0x20 && config.address_right() != 0
    }

    pub fn set_slider_3d(&mut self, value: f32) {
        self.config.slider_3d = value;
        memory::config::set_slider_3d(self.memory.phys.shared_page_mut(), value);
    }

    pub fn gpu_screen(&mut self, screen: zakuro_common::Screen) -> Option<zakuro_gpu::GpuScreen> {
        self.gpu_picture(screen, false)
    }

    pub fn gpu_right_eye(&mut self) -> Option<zakuro_gpu::GpuScreen> {
        if !self.draws_in_3d() {
            return None;
        }
        self.gpu_picture(zakuro_common::Screen::Top, true)
    }

    fn gpu_picture(&mut self, screen: zakuro_common::Screen, right: bool) -> Option<zakuro_gpu::GpuScreen> {
        if !self.gpu.shows_directly() {
            return None;
        }
        let now = self.screen_ref(screen, right)?;
        let between = if self.pacing.between { self.gpu.between_image(now) } else { None };
        let used_between = between.is_some();
        let image = between.or_else(|| self.gpu.screen_image(now))?;
        if screen == zakuro_common::Screen::Top && !right && is_new(&mut self.pacing.put_up, (now, used_between)) {
            DISTINCT_PICTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Some(image)
    }

    pub fn upright_screen(&mut self, screen: zakuro_common::Screen, between: bool) -> Option<Screen> {
        let now = self.screen_ref(screen, false)?;
        let (image, scale2) = self.gpu.upright_picture(now, between)?;
        Some((image, screen.width() * scale2 / 2, screen.height() * scale2 / 2))
    }

    pub fn film(&mut self, at: u64) -> Option<(u64, [Screen; 2])> {
        let screens = [zakuro_common::Screen::Top, zakuro_common::Screen::Bottom].map(|screen| {
            let image = self.screen_ref(screen, false).and_then(|now| self.gpu.screen_image(now));
            image.ok_or_else(|| (std::sync::Arc::new(self.read_screen(screen)), screen.width(), screen.height()))
        });
        self.gpu.film(at, screens)
    }

    fn scaled_screen(&mut self, screen: zakuro_common::Screen, right: bool) -> Option<Screen> {
        let (width, height) = (screen.width(), screen.height());
        let index = match screen {
            _ if right => 2,
            zakuro_common::Screen::Top => 0,
            zakuro_common::Screen::Bottom => 1,
        };
        let Some(now) = self.screen_ref(screen, right) else {
            self.showing[index] = None;
            return None;
        };
        let show = if self.speculating() { now } else { self.showing[index].replace(now).unwrap_or(now) };
        let (image, scale2) = self.gpu.scaled_picture(show).or_else(|| self.gpu.scaled_picture(now))?;
        if index == 0 && is_new(&mut self.pacing.put_up, (now, false)) {
            DISTINCT_PICTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Some((image, width * scale2 / 2, height * scale2 / 2))
    }

    fn screen_ref(&mut self, screen: zakuro_common::Screen, right: bool) -> Option<zakuro_gpu::ScreenRef> {
        let (width, height) = (screen.width(), screen.height());
        let index = match screen {
            zakuro_common::Screen::Top => 0,
            zakuro_common::Screen::Bottom => 1,
        };
        let config = self.gpu.framebuffers[index];
        let address = if right { config.address_right() } else { config.address_left() };
        let format = config.color_format();
        let bpp = format.bytes_per_pixel() as u32;
        let stride = if config.stride == 0 { height * bpp } else { config.stride };
        if self.lcd_force_black || address == 0 || !stride.is_multiple_of(bpp) || stride < height * bpp {
            return None;
        }
        let base = services::gsp::physical_to_virtual(self, address);
        let len = width * stride;
        let mut guest = GuestMemory { linear_base: self.kernel.linear_base, memory: &mut self.memory, writes: 0 };
        if let Some(bytes) = guest.slice(base, len as usize) {
            return self.gpu.scaled_screen(base, (height, width), stride / bpp, format, bytes);
        }
        let mut bytes = vec![0u8; len as usize];
        self.memory.read_bytes(base, &mut bytes);
        self.gpu.scaled_screen(base, (height, width), stride / bpp, format, &bytes)
    }

    pub fn read_screen(&mut self, screen: zakuro_common::Screen) -> Vec<u8> {
        self.read_screen_at(screen, false)
    }

    fn read_screen_at(&mut self, screen: zakuro_common::Screen, right: bool) -> Vec<u8> {
        let (width, height) = (screen.width(), screen.height());
        let mut out = vec![0u8; (width * height * 4) as usize];
        let (source, stride, format) = self.screen_source(screen, right);
        upright(&mut out, &source, stride, format, width, height);
        out
    }

    fn screen_source(&mut self, screen: zakuro_common::Screen, right: bool) -> (Vec<u8>, usize, ColorFormat) {
        let index = match screen {
            zakuro_common::Screen::Top => 0,
            zakuro_common::Screen::Bottom => 1,
        };
        let config = self.gpu.framebuffers[index];
        let format = config.color_format();
        let stride = if config.stride == 0 {
            screen.height() * format.bytes_per_pixel() as u32
        } else {
            config.stride
        };
        let address = if right { config.address_right() } else { config.address_left() };
        if self.lcd_force_black || address == 0 {
            return (Vec::new(), stride as usize, format);
        }

        let base = services::gsp::physical_to_virtual(self, address);
        let source_len = (stride * screen.width()) as usize;
        self.sync_gpu(base, source_len as u32);
        let mut source = vec![0u8; source_len];
        self.memory.read_bytes(base, &mut source);
        (source, stride as usize, format)
    }

    pub fn instruction_counts(&self) -> (u64, u64) {
        let fallbacks = self.recompiled.as_ref().map_or(0, |library| library.fallbacks());
        (self.interpreted_instructions + fallbacks, self.interpreted_instructions + self.recompiled_instructions)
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
        if self.gpu.interpolates() {
            line += &format!(" | in between {}", self.pacing.shown);
        }
        if self.recompiled.is_some() {
            line += &format!(" | interpreted {:.2}%", interpreted_percent((0, 0), self.instruction_counts()));
        }
        line
    }
}

fn physical(linear_base: u32, addr: u32) -> Option<u32> {
    if (VRAM_VADDR..VRAM_VADDR + VRAM_SIZE).contains(&addr) {
        Some(VRAM_PADDR + (addr - VRAM_VADDR))
    } else if addr >= linear_base && addr - linear_base < FCRAM_SIZE_NEW3DS {
        Some(FCRAM_PADDR + (addr - linear_base))
    } else {
        None
    }
}

struct GuestMemory<'a> {
    memory: &'a mut Memory,
    linear_base: u32,
    writes: u64,
}

impl GuestMemory<'_> {
    fn physical(&self, addr: u32) -> Option<u32> {
        physical(self.linear_base, addr)
    }

    fn host(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
        let physical = self.physical(addr)?;
        self.memory.phys.host_slice_mut(physical, u32::try_from(len).ok()?)
    }
}

impl GpuMemory for GuestMemory<'_> {
    fn read(&mut self, addr: u32, out: &mut [u8]) {
        self.memory.read_bytes(addr, out);
    }

    fn write(&mut self, addr: u32, data: &[u8]) {
        self.writes += 1;
        self.memory.write_bytes(addr, data);
    }

    fn mapped(&mut self, addr: u32, len: u32) -> bool {
        (addr & !0xFFF..addr + len).step_by(0x1000).all(|page| self.physical(page).is_some() && self.memory.page_read(page).is_some())
    }

    fn read_u32(&mut self, addr: u32) -> u32 {
        self.memory.peek32(addr)
    }

    fn guard(&mut self, addr: u32, len: u32) {
        self.memory.guard_cpu_reads(addr, len);
    }

    fn guard_writes(&mut self, addr: u32, len: u32) {
        self.memory.guard_cpu_writes(addr, len);
    }

    fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
        self.host(addr, len).map(|slice| &*slice)
    }

    fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
        self.writes += 1;
        if let Some(physical) = self.physical(addr) {
            self.memory.wrote_physical(physical, u32::try_from(len).ok()?);
        }
        self.host(addr, len)
    }

    fn writes(&self) -> Option<u64> {
        Some(self.writes)
    }

    fn watch(&mut self, addr: u32, len: u32) -> Option<u64> {
        let physical = self.physical(addr)?;
        self.memory.phys.host_slice_mut(physical, len)?;
        Some(self.memory.watch_physical(physical, len))
    }

    fn unchanged(&mut self, addr: u32, len: u32, watch: u64) -> bool {
        self.physical(addr).is_some_and(|physical| self.memory.unchanged_physical(physical, len, watch))
    }

    fn translate(&self, paddr: u32) -> u32 {
        if paddr >= FCRAM_PADDR {
            self.linear_base + (paddr - FCRAM_PADDR)
        } else if (VRAM_PADDR..VRAM_PADDR + VRAM_SIZE).contains(&paddr) {
            VRAM_VADDR + (paddr - VRAM_PADDR)
        } else {
            paddr
        }
    }
}

unsafe fn sync_for_cpu(gpu: *mut (), linear_base: u32, memory: &mut Memory, addr: u32, len: u32) {
    log::debug!(
        target: "zakuro_core::memory",
        "the CPU reads 0x{addr:08X}..0x{:08X}, which the GPU drew, written back first",
        addr.wrapping_add(len)
    );
    let gpu = unsafe { &mut *(gpu as *mut Gpu) };
    gpu.sync_depth(&mut GuestMemory { memory, linear_base, writes: 0 }, addr, len);
}

unsafe fn sync_for_cpu_write(gpu: *mut (), linear_base: u32, memory: &mut Memory, addr: u32, len: u32) {
    log::debug!(
        target: "zakuro_core::memory",
        "the CPU writes 0x{addr:08X}..0x{:08X}, which the GPU drew, written back first",
        addr.wrapping_add(len)
    );
    let gpu = unsafe { &mut *(gpu as *mut Gpu) };
    gpu.sync_memory(&mut GuestMemory { memory, linear_base, writes: 0 }, addr, len);
}

impl Drop for System {
    fn drop(&mut self) {
        if let Some(hints) = &mut self.hints {
            hints.save();
        }
    }
}

fn upright(out: &mut [u8], source: &[u8], stride: usize, format: ColorFormat, width: u32, height: u32) {
    fn turn<const BPP: usize>(out: &mut [u8], source: &[u8], stride: usize, (width, height): (usize, usize), decode: impl Fn(&[u8]) -> [u8; 4]) {
        let out = &mut out.as_chunks_mut::<4>().0[..width * height];
        for x in 0..width {
            let column = source.get(x * stride..).unwrap_or(&[]);
            let column = &column[..column.len().min(height * BPP)];
            for (up, pixel) in column.as_chunks::<BPP>().0.iter().enumerate() {
                out[(height - 1 - up) * width + x] = decode(pixel);
            }
        }
    }
    let size = (width as usize, height as usize);
    match format {
        ColorFormat::Rgba8 => turn::<4>(out, source, stride, size, |p| ColorFormat::Rgba8.decode(p)),
        ColorFormat::Rgb8 => turn::<3>(out, source, stride, size, |p| ColorFormat::Rgb8.decode(p)),
        ColorFormat::Rgb565 => turn::<2>(out, source, stride, size, |p| ColorFormat::Rgb565.decode(p)),
        ColorFormat::Rgb5A1 => turn::<2>(out, source, stride, size, |p| ColorFormat::Rgb5A1.decode(p)),
        ColorFormat::Rgba4 => turn::<2>(out, source, stride, size, |p| ColorFormat::Rgba4.decode(p)),
    }
}

fn grow(pixels: &[u8], width: u32, scale: u32) -> Vec<u8> {
    let (width, scale) = (width as usize, scale as usize);
    let mut out = vec![0u8; pixels.len() * scale * scale];
    let line = width * 4 * scale;
    for (row, rows) in pixels.chunks_exact(width * 4).zip(out.chunks_exact_mut(line * scale)) {
        let (first, others) = rows.split_at_mut(line);
        for (pixel, run) in row.as_chunks::<4>().0.iter().zip(first.as_chunks_mut::<4>().0.chunks_exact_mut(scale)) {
            run.fill(*pixel);
        }
        for other in others.chunks_exact_mut(line) {
            other.copy_from_slice(first);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel::object::KObject;
    use kernel::thread::ThreadStatus;
    use zakuro_cpu::Bus;

    #[test]
    #[ignore]
    fn grow_speed() {
        let (width, height) = (320usize, 240usize);
        let pixels: Vec<u8> = (0..(width * height * 4) as u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let plain = |scale: usize| {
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
        };
        for scale in [2usize, 3, 4] {
            assert_eq!(plain(scale), grow(&pixels, width as u32, scale as u32));
            let time = |work: &dyn Fn() -> Vec<u8>| {
                let start = std::time::Instant::now();
                for _ in 0..50 {
                    std::hint::black_box(work());
                }
                start.elapsed().as_secs_f64() * 1000.0 / 50.0
            };
            let before = time(&|| plain(std::hint::black_box(scale)));
            let after = time(&|| grow(&pixels, width as u32, std::hint::black_box(scale) as u32));
            println!("grow {scale}x: before {before:.3} ms, after {after:.3} ms");
        }
    }

    fn bottom_screen_in_vram() -> System {
        let mut system = System::new(Config::default());
        system.memory.map(zakuro_common::memory_map::VRAM_VADDR, 0x1800_0000, 0x60000, Permission::READ | Permission::WRITE, MemoryState::Static);
        let noise: Vec<u8> = (0..240 * 320 * 3usize).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        system.memory.write_bytes(zakuro_common::memory_map::VRAM_VADDR, &noise);
        let config = &mut system.gpu.framebuffers[1];
        (config.address_a_left, config.stride, config.format) = (0x1800_0000, 720, 1);
        system
    }

    #[test]
    fn an_unchanged_screen_is_the_same_picture_and_a_changed_one_is_not() {
        use zakuro_common::Screen::Bottom;
        let mut system = bottom_screen_in_vram();
        let first = system.read_screen_scaled(Bottom);
        assert!(*first.0 == system.read_screen(Bottom) && first.0.iter().any(|&b| b != 0));
        assert!(std::sync::Arc::ptr_eq(&first.0, &system.read_screen_scaled(Bottom).0));
        system.memory.write_bytes(zakuro_common::memory_map::VRAM_VADDR + 5000, &[1, 2, 3]);
        let written = system.read_screen_scaled(Bottom);
        assert!(*written.0 != *first.0 && *written.0 == system.read_screen(Bottom));
        system.gpu.framebuffers[1].format = 2;
        let other = system.read_screen_scaled(Bottom);
        assert!(*other.0 != *written.0 && *other.0 == system.read_screen(Bottom));
        system.gpu.framebuffers[1].address_a_left = 0;
        assert!(system.read_screen_scaled(Bottom).0.iter().all(|&b| b == 0));
    }

    #[test]
    #[ignore]
    fn screen_copy_speed() {
        use std::hint::black_box;
        use zakuro_common::Screen::Bottom;
        fn each(mut work: impl FnMut()) -> f64 {
            let start = std::time::Instant::now();
            (0..2000).for_each(|_| work());
            start.elapsed().as_secs_f64() * 1000.0 / 2000.0
        }
        let mut system = bottom_screen_in_vram();
        let last = system.read_screen(Bottom);
        let before = each(|| {
            black_box(system.read_screen(Bottom) == *black_box(&last));
        });
        let after = each(|| {
            black_box(system.read_screen_scaled(Bottom));
        });
        let mut n = 0u8;
        let changing = each(|| {
            n = n.wrapping_add(1);
            system.memory.write_bytes(zakuro_common::memory_map::VRAM_VADDR, &[n]);
            black_box(system.read_screen_scaled(Bottom));
        });
        eprintln!("still screen: {before:.3} ms before, {after:.3} ms after; changing screen {changing:.3} ms after");
    }

    #[test]
    #[ignore]
    fn upright_speed() {
        let (width, height) = (320usize, 240usize);
        for raw in 0..5 {
            let format = ColorFormat::from_raw(raw);
            let bpp = format.bytes_per_pixel();
            for (stride, len) in [(height * bpp, height * bpp * width), (256 * bpp, 256 * bpp * width - 7), (200 * bpp, 200 * bpp * width)] {
                let source: Vec<u8> = (0..len as u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
                let plain = |format: ColorFormat| {
                    let mut out = vec![0u8; width * height * 4];
                    for x in 0..width {
                        for y in 0..height {
                            let at = x * stride + (height - 1 - y) * bpp;
                            if at + bpp > source.len() {
                                continue;
                            }
                            let to = (y * width + x) * 4;
                            out[to..to + 4].copy_from_slice(&format.decode(&source[at..at + bpp]));
                        }
                    }
                    out
                };
                let turned = || {
                    let mut out = vec![0u8; width * height * 4];
                    upright(&mut out, &source, stride, std::hint::black_box(format), width as u32, height as u32);
                    out
                };
                assert_eq!(plain(format), turned(), "{format:?} stride {stride}");
                if stride != height * bpp {
                    continue;
                }
                let time = |work: &dyn Fn() -> Vec<u8>| {
                    let start = std::time::Instant::now();
                    for _ in 0..200 {
                        std::hint::black_box(work());
                    }
                    start.elapsed().as_secs_f64() * 1e6 / 200.0
                };
                println!("screen {format:?}: before {:.1} us, after {:.1} us", time(&|| plain(std::hint::black_box(format))), time(&turned));
            }
        }
    }

    #[test]
    fn guest_refresh_rate_changes_vblank_without_changing_the_clock() {
        let mut system = System::new(Config::default());
        assert_eq!(system.guest_refresh_rate(), 60);
        assert_eq!(system.run_frame(), FrameOutcome::Completed);
        assert_eq!(system.cpu.cycles, CYCLES_PER_FRAME);
        let audio_boundary = system.next_audio_frame;
        system.set_guest_refresh_rate(120);
        assert_eq!(system.guest_frame_cycles(), CYCLES_PER_FRAME / 2);
        assert_eq!(system.next_audio_frame, audio_boundary);
        assert_eq!(system.run_frame(), FrameOutcome::Completed);
        assert_eq!(system.run_frame(), FrameOutcome::Completed);
        assert_eq!(system.cpu.cycles, CYCLES_PER_FRAME * 2);
        assert_eq!(system.frames, 3);
        system.set_guest_refresh_rate(0);
        assert_eq!(system.guest_refresh_rate(), 60);
        assert_eq!(system.next_frame_boundary, CYCLES_PER_FRAME * 3);
    }

    #[test]
    fn distinct_pictures_follow_the_picture_and_its_between() {
        let count = |shown: &[(u32, bool)]| {
            let mut last = None;
            shown.iter().filter(|now| is_new(&mut last, **now)).count()
        };
        assert_eq!(count(&[(1, false), (1, false)]), 1);
        assert_eq!(count(&[(1, true), (1, false)]), 2);
        assert_eq!(count(&[(1, false), (1, false), (2, false)]), 2);
    }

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
        one_thread_running(system, &[0xEAFF_FFFE])
    }

    pub(crate) fn one_thread_running(system: &mut System, code: &[u32]) -> ThreadId {
        use memory::{MemoryState, Permission};
        let block = system.memory.phys.allocate(memory::MemoryRegion::Application, 0x1000).unwrap();
        system.memory.map(0x0010_0000, block.addr, 0x1000, Permission::RW | Permission::EXECUTE, MemoryState::Code);
        for (index, word) in code.iter().enumerate() {
            system.memory.write32(0x0010_0000 + index as u32 * 4, *word);
        }
        let id = system.kernel.create_thread("main", 0x0010_0000, 0x0010_0F00, 0, 0x30, 0);
        system.map_tls_page(id);
        system.kernel.schedule(&mut system.cpu, 0);
        assert_eq!(system.kernel.current_thread, Some(id));
        system.cpu.regs[0] = 0x0010_0800;
        id
    }

    const POLLING: [u32; 15] = [
        0xEF00_0028,
        0xE289_9001,
        0xE3E0_0000,
        0xE3E0_4000,
        0xE1A0_1008,
        0xE3A0_2001,
        0xE3A0_3000,
        0xEF00_0025,
        0xEF00_0028,
        0xE1A0_0005,
        0xEF00_0014,
        0xE1A0_0006,
        0xE3A0_1000,
        0xEF00_000A,
        0xEAFF_FFF0,
    ];

    const TICKING: [u32; 4] = [
        0xEF00_0028,
        0xE289_9001,
        0xE087_7000,
        0xEAFF_FFFB,
    ];

    const LOCKING: [u32; 17] = [
        0xE289_9001,
        0xE3E0_0000,
        0xE3E0_4000,
        0xE1A0_1008,
        0xE3A0_2001,
        0xE3A0_3000,
        0xEF00_0025,
        0xE3E0_0000,
        0xE1A0_1008,
        0xEF00_0025,
        0xEF00_0028,
        0xE087_7000,
        0xE1A0_0005,
        0xEF00_0014,
        0xE1A0_0005,
        0xEF00_0014,
        0xEAFF_FFEE,
    ];

    const HOLDING: [u32; 18] = [
        0xE289_9001,
        0xE3E0_0000,
        0xE3E0_4000,
        0xE1A0_1008,
        0xE3A0_2001,
        0xE3A0_3000,
        0xEF00_0025,
        0xE3E0_0000,
        0xE1A0_1008,
        0xEF00_0025,
        0xE1A0_0005,
        0xEF00_0014,
        0xE1A0_0006,
        0xE3A0_1000,
        0xEF00_000A,
        0xE1A0_0005,
        0xEF00_0014,
        0xEAFF_FFED,
    ];

    const TIMING: [u32; 12] = [
        0xE1A0_000A,
        0xE3A0_1000,
        0xE1A0_2006,
        0xE3A0_3000,
        0xE3A0_4000,
        0xEF00_001B,
        0xEF00_0028,
        0xE087_7000,
        0xEF00_0028,
        0xE087_7000,
        0xE289_9001,
        0xEAFF_FFF3,
    ];

    const WAITING: [u32; 6] = [
        0xE1A0_000A,
        0xE3E0_2000,
        0xE3E0_3000,
        0xEF00_0024,
        0xE289_9001,
        0xEAFF_FFF9,
    ];

    const NESTING: [u32; 17] = [
        0xE289_9001,
        0xE3E0_0000,
        0xE3E0_4000,
        0xE1A0_1008,
        0xE3A0_2001,
        0xE3A0_3000,
        0xEF00_0025,
        0xE28C_C001,
        0xE35C_0002,
        0xBAFF_FFF6,
        0xEF00_0028,
        0xE087_7000,
        0xE1A0_0005,
        0xEF00_0014,
        0xE25C_C001,
        0x1AFF_FFFB,
        0xEAFF_FFEE,
    ];

    const SCHEDULING: [u32; 23] = [
        0xEF00_0028,
        0xE1A0_7000,
        0xE59B_2000,
        0xE59B_3004,
        0xE050_2002,
        0xE0D1_3003,
        0x2A00_0009,
        0xE3E0_0000,
        0xE3E0_4000,
        0xE1A0_1008,
        0xE3A0_2001,
        0xE3A0_3000,
        0xEF00_0025,
        0xE1A0_0005,
        0xEF00_0014,
        0xE58B_700C,
        0xEAFF_FFEE,
        0xE090_2006,
        0xE2A1_3000,
        0xE58B_2000,
        0xE58B_3004,
        0xE289_9001,
        0xEAFF_FFE8,
    ];

    const POSTING: [u32; 10] = [
        0xE1A0_0006,
        0xE3A0_1000,
        0xEF00_000A,
        0xEF00_0028,
        0xE59F_300C,
        0xE280_2A05,
        0xE583_2000,
        0xE583_1004,
        0xEAFF_FFF6,
        TARGETS_AT,
    ];

    const LEAVING: [u32; 21] = [
        0xEF00_0028,
        0xE59B_2000,
        0xE59B_3004,
        0xE050_2002,
        0xE0D1_3003,
        0x3A00_0005,
        0xE090_2006,
        0xE2A1_3000,
        0xE58B_2000,
        0xE58B_3004,
        0xE289_9001,
        0xEAFF_FFF3,
        0xE3E0_0000,
        0xE3E0_4000,
        0xE1A0_1008,
        0xE3A0_2001,
        0xE3A0_3000,
        0xEF00_0025,
        0xE1A0_0005,
        0xEF00_0014,
        0xEAFF_FFEA,
    ];

    const TWICE: [u32; 24] = [
        0xEB00_001E,
        0xE1A0_7000,
        0xEB00_001C,
        0xE59B_2000,
        0xE59B_3004,
        0xE050_2002,
        0xE0D1_3003,
        0x2A00_0009,
        0xE3E0_0000,
        0xE3E0_4000,
        0xE1A0_1008,
        0xE3A0_2001,
        0xE3A0_3000,
        0xEF00_0025,
        0xE1A0_0005,
        0xEF00_0014,
        0xE58B_700C,
        0xEAFF_FFED,
        0xE090_2006,
        0xE2A1_3000,
        0xE58B_2000,
        0xE58B_3004,
        0xE289_9001,
        0xEAFF_FFE7,
    ];

    const TICKER: [u32; 6] = [
        0xE52D_E004,
        0xEB00_0001,
        0xE49D_F004,
        0xE1A0_0000,
        0xEF00_0028,
        0xE12F_FF1E,
    ];

    const SETTLING: [u32; 15] = [
        0xEF00_0028,
        0xE59B_2000,
        0xE59B_3004,
        0xE050_2002,
        0xE0D1_3003,
        0x2A00_0001,
        0xE58B_000C,
        0xEAFF_FFF7,
        0xE59B_200C,
        0xE092_2006,
        0xE2A1_3000,
        0xE58B_2000,
        0xE58B_3004,
        0xE289_9001,
        0xEAFF_FFF0,
    ];

    const TALLYING: [u32; 6] = [
        0xEF00_0028,
        0xE59B_2008,
        0xE282_2001,
        0xE58B_2008,
        0xE3A0_2000,
        0xEAFF_FFF9,
    ];

    const MUTEX_HANDLE_AT: u32 = 0x0010_0800;
    const TARGETS_AT: u32 = 0x0010_0880;

    fn block(at: u32) -> Option<(i32, Option<u32>, u32)> {
        Some(match at {
            0x0010_0000 => (1, Some(0x28), 0x0010_0004),
            0x0010_0004 => (7, Some(0x25), 0x0010_0020),
            0x0010_0020 => (1, Some(0x28), 0x0010_0024),
            0x0010_0024 => (2, Some(0x14), 0x0010_002C),
            0x0010_002C => (3, Some(0x0A), 0x0010_0038),
            0x0010_0038 => (1, None, 0x0010_0000),
            0x0010_0040 => (1, Some(0x28), 0x0010_0044),
            0x0010_0044 => (3, None, 0x0010_0040),
            0x0010_0060 => (7, Some(0x25), 0x0010_007C),
            0x0010_007C => (3, Some(0x25), 0x0010_0088),
            0x0010_0088 => (1, Some(0x28), 0x0010_008C),
            0x0010_008C => (3, Some(0x14), 0x0010_0098),
            0x0010_0098 => (2, Some(0x14), 0x0010_00A0),
            0x0010_00A0 => (1, None, 0x0010_0060),
            0x0010_0100 => (7, Some(0x25), 0x0010_011C),
            0x0010_011C => (3, Some(0x25), 0x0010_0128),
            0x0010_0128 => (2, Some(0x14), 0x0010_0130),
            0x0010_0130 => (3, Some(0x0A), 0x0010_013C),
            0x0010_013C => (2, Some(0x14), 0x0010_0144),
            0x0010_0144 => (1, None, 0x0010_0100),
            0x0010_0180 => (6, Some(0x1B), 0x0010_0198),
            0x0010_0198 => (1, Some(0x28), 0x0010_019C),
            0x0010_019C => (2, Some(0x28), 0x0010_01A4),
            0x0010_01A4 => (3, None, 0x0010_0180),
            0x0010_0200 => (4, Some(0x24), 0x0010_0210),
            0x0010_0210 => (2, None, 0x0010_0200),
            0x0010_0280 => (1, None, 0x0010_0284),
            0x0010_0284 => (6, Some(0x25), 0x0010_029C),
            0x0010_029C => (3, None, 0x0010_02A8),
            0x0010_02A8 => (1, Some(0x28), 0x0010_02AC),
            0x0010_02AC => (1, None, 0x0010_02B0),
            0x0010_02B0 => (2, Some(0x14), 0x0010_02B8),
            0x0010_02B8 => (2, None, 0x0010_02C0),
            0x0010_02C0 => (1, None, 0x0010_0280),
            0x0010_0300 => (1, Some(0x28), 0x0010_0304),
            0x0010_0304 => (6, None, 0x0010_031C),
            0x0010_031C => (6, Some(0x25), 0x0010_0334),
            0x0010_0334 => (2, Some(0x14), 0x0010_033C),
            0x0010_033C => (2, None, 0x0010_0300),
            0x0010_0344 => (6, None, 0x0010_0300),
            0x0010_0380 => (3, Some(0x0A), 0x0010_038C),
            0x0010_038C => (1, Some(0x28), 0x0010_0390),
            0x0010_0390 => (5, None, 0x0010_0380),
            0x0010_03C0 => (1, Some(0x28), 0x0010_03C4),
            0x0010_03C4 => (5, None, 0x0010_03C0),
            0x0010_0400 => (1, Some(0x28), 0x0010_0404),
            0x0010_0404 => (11, None, 0x0010_0400),
            0x0010_0430 => (6, Some(0x25), 0x0010_0448),
            0x0010_0448 => (2, Some(0x14), 0x0010_0450),
            0x0010_0450 => (1, None, 0x0010_0400),
            0x0010_0480 => (1, None, 0x0010_0500),
            0x0010_0484 => (2, None, 0x0010_0500),
            0x0010_048C => (5, None, 0x0010_04A0),
            0x0010_04A0 => (6, Some(0x25), 0x0010_04B8),
            0x0010_04B8 => (2, Some(0x14), 0x0010_04C0),
            0x0010_04C0 => (2, None, 0x0010_0480),
            0x0010_04C8 => (6, None, 0x0010_0480),
            0x0010_0500 => (2, None, 0x0010_0510),
            0x0010_0508 => (1, None, 0),
            0x0010_0510 => (1, Some(0x28), 0x0010_0514),
            0x0010_0514 => (1, None, 0),
            0x0010_0540 => (1, Some(0x28), 0x0010_0544),
            0x0010_0544 => (5, None, 0x0010_0558),
            0x0010_0558 => (2, None, 0x0010_0540),
            0x0010_0560 => (7, None, 0x0010_0540),
            _ => return None,
        })
    }

    static TICKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    static HELD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    unsafe fn word_at(ctx: *mut recomp_abi::Context, address: u32) -> Option<u32> {
        unsafe {
            let page = *(*ctx).read_pages.add(address as usize >> 12);
            let offset = (address & 0xFFF) as usize;
            (!page.is_null() && offset <= 0xFFC).then(|| u32::from_le_bytes(std::array::from_fn(|i| *page.add(offset + i))))
        }
    }

    unsafe fn set_word(ctx: *mut recomp_abi::Context, address: u32, value: u32) {
        unsafe {
            let page = *(*ctx).write_pages.add(address as usize >> 12);
            let offset = (address & 0xFFF) as usize;
            if !page.is_null() && offset <= 0xFFC {
                for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
                    *page.add(offset + i) = byte;
                }
            } else {
                ((*(*ctx).host).write32)(ctx, address, value);
            }
        }
    }

    unsafe fn subtract_flags(ctx: *mut recomp_abi::Context, a: u32, b: u32) -> bool {
        unsafe {
            let (result, borrow) = a.overflowing_sub(b);
            let overflow = (a as i32).overflowing_sub(b as i32).1;
            (*ctx).n = (result >> 31) as u8;
            (*ctx).z = (result == 0) as u8;
            (*ctx).c = !borrow as u8;
            (*ctx).v = overflow as u8;
            (*ctx).n != (*ctx).v
        }
    }

    unsafe fn answered(ctx: *mut recomp_abi::Context, at: u32) {
        unsafe {
            (*ctx).tick_last = (*ctx).tick_end - (*ctx).budget as i64 as u64;
            (*ctx).trail[(*ctx).done as usize % recomp_abi::TRAIL] = at;
            (*ctx).done += 1;
        }
    }

    unsafe extern "C" fn polling<const IN_PLACE: bool>(ctx: *mut recomp_abi::Context) -> u32 {
        unsafe {
            let mut at = (*ctx).r[15];
            loop {
                let Some((size, svc, mut next)) = block(at) else {
                    (*ctx).exit = recomp_abi::EXIT_UNWIND;
                    return recomp_abi::STOPPED;
                };
                if (*ctx).budget < size {
                    (*ctx).r[15] = at;
                    (*ctx).exit = recomp_abi::EXIT_BUDGET;
                    return recomp_abi::STOPPED;
                }
                (*ctx).budget -= size;
                match at {
                    0x0010_0004 | 0x0010_0060 | 0x0010_0100 => {
                        (*ctx).r[9] = (*ctx).r[9].wrapping_add(1);
                        (*ctx).r[0] = u32::MAX;
                        (*ctx).r[4] = u32::MAX;
                        (*ctx).r[1] = (*ctx).r[8];
                        (*ctx).r[2] = 1;
                        (*ctx).r[3] = 0;
                    }
                    0x0010_0024 | 0x0010_0128 | 0x0010_013C => (*ctx).r[0] = (*ctx).r[5],
                    0x0010_002C | 0x0010_0130 => {
                        (*ctx).r[0] = (*ctx).r[6];
                        (*ctx).r[1] = 0;
                    }
                    0x0010_0044 => {
                        (*ctx).r[9] = (*ctx).r[9].wrapping_add(1);
                        (*ctx).r[7] = (*ctx).r[7].wrapping_add((*ctx).r[0]);
                    }
                    0x0010_007C | 0x0010_011C => {
                        (*ctx).r[0] = u32::MAX;
                        (*ctx).r[1] = (*ctx).r[8];
                    }
                    0x0010_008C => {
                        (*ctx).r[7] = (*ctx).r[7].wrapping_add((*ctx).r[0]);
                        (*ctx).r[0] = (*ctx).r[5];
                    }
                    0x0010_0098 => (*ctx).r[0] = (*ctx).r[5],
                    0x0010_0180 => {
                        let r = &mut (*ctx).r;
                        (r[0], r[1], r[2], r[3], r[4]) = (r[10], 0, r[6], 0, 0);
                    }
                    0x0010_019C => (*ctx).r[7] = (*ctx).r[7].wrapping_add((*ctx).r[0]),
                    0x0010_01A4 => {
                        (*ctx).r[7] = (*ctx).r[7].wrapping_add((*ctx).r[0]);
                        (*ctx).r[9] = (*ctx).r[9].wrapping_add(1);
                    }
                    0x0010_0200 => {
                        let r = &mut (*ctx).r;
                        (r[0], r[2], r[3]) = (r[10], u32::MAX, u32::MAX);
                    }
                    0x0010_0210 => (*ctx).r[9] = (*ctx).r[9].wrapping_add(1),
                    0x0010_0280 => (*ctx).r[9] = (*ctx).r[9].wrapping_add(1),
                    0x0010_0284 => {
                        let r = &mut (*ctx).r;
                        (r[0], r[4], r[1], r[2], r[3]) = (u32::MAX, u32::MAX, r[8], 1, 0);
                    }
                    0x0010_029C => {
                        (*ctx).r[12] = (*ctx).r[12].wrapping_add(1);
                        let less = subtract_flags(ctx, (*ctx).r[12], 2);
                        if less {
                            next = 0x0010_0284;
                        }
                    }
                    0x0010_02AC => (*ctx).r[7] = (*ctx).r[7].wrapping_add((*ctx).r[0]),
                    0x0010_02B0 => (*ctx).r[0] = (*ctx).r[5],
                    0x0010_02B8 => {
                        let held = (*ctx).r[12];
                        subtract_flags(ctx, held, 1);
                        (*ctx).r[12] = held.wrapping_sub(1);
                        if (*ctx).z == 0 {
                            next = 0x0010_02B0;
                        }
                    }
                    0x0010_0304 => {
                        let r = &mut (*ctx).r;
                        r[7] = r[0];
                        let (low, high) = (word_at(ctx, r[11]).unwrap(), word_at(ctx, r[11] + 4).unwrap());
                        let (below, borrow) = r[0].overflowing_sub(low);
                        let (part, first) = r[1].overflowing_sub(high);
                        let (above, second) = part.overflowing_sub(borrow as u32);
                        let overflow = ((r[1] ^ high) & (r[1] ^ above)) >> 31 != 0;
                        (r[2], r[3]) = (below, above);
                        (*ctx).n = (above >> 31) as u8;
                        (*ctx).z = (above == 0) as u8;
                        (*ctx).c = !(first || second) as u8;
                        (*ctx).v = overflow as u8;
                        if (*ctx).c != 0 {
                            next = 0x0010_0344;
                        }
                    }
                    0x0010_031C => {
                        let r = &mut (*ctx).r;
                        (r[0], r[4], r[1], r[2], r[3]) = (u32::MAX, u32::MAX, r[8], 1, 0);
                    }
                    0x0010_0334 => (*ctx).r[0] = (*ctx).r[5],
                    0x0010_033C => {
                        ((*(*ctx).host).interpret)(ctx, 0x0010_033C, SCHEDULING[15]);
                        if (*ctx).exit != 0 {
                            return recomp_abi::STOPPED;
                        }
                    }
                    0x0010_0344 => {
                        let r = &mut (*ctx).r;
                        let (low, step) = (r[0], r[6]);
                        let (sum, carry) = low.overflowing_add(step);
                        let above = r[1].wrapping_add(carry as u32);
                        (r[2], r[3]) = (sum, above);
                        let at = r[11];
                        (*ctx).n = (sum >> 31) as u8;
                        (*ctx).z = (sum == 0) as u8;
                        (*ctx).c = carry as u8;
                        (*ctx).v = (((low ^ sum) & (step ^ sum)) >> 31 != 0) as u8;
                        ((*(*ctx).host).interpret)(ctx, 0x0010_034C, SCHEDULING[19]);
                        if (*ctx).exit != 0 {
                            return recomp_abi::STOPPED;
                        }
                        set_word(ctx, at + 4, above);
                        (*ctx).r[9] = (*ctx).r[9].wrapping_add(1);
                    }
                    0x0010_0390 => {
                        let r = &mut (*ctx).r;
                        (r[3], r[2]) = (TARGETS_AT, r[0].wrapping_add(0x5000));
                        let (low, high) = (r[2], r[1]);
                        set_word(ctx, TARGETS_AT, low);
                        set_word(ctx, TARGETS_AT + 4, high);
                    }
                    0x0010_0404 => {
                        let r = &mut (*ctx).r;
                        let (low, high) = (word_at(ctx, r[11]).unwrap(), word_at(ctx, r[11] + 4).unwrap());
                        let (below, borrow) = r[0].overflowing_sub(low);
                        let (part, first) = r[1].overflowing_sub(high);
                        let (above, second) = part.overflowing_sub(borrow as u32);
                        (r[2], r[3]) = (below, above);
                        (*ctx).n = (above >> 31) as u8;
                        (*ctx).z = (above == 0) as u8;
                        (*ctx).c = !(first || second) as u8;
                        (*ctx).v = (((r[1] ^ high) & (r[1] ^ above)) >> 31 != 0) as u8;
                        if (*ctx).c == 0 {
                            next = 0x0010_0430;
                        } else {
                            let r = &mut (*ctx).r;
                            let (low, step) = (r[0], r[6]);
                            let (sum, carry) = low.overflowing_add(step);
                            let above = r[1].wrapping_add(carry as u32);
                            (r[2], r[3]) = (sum, above);
                            r[9] = r[9].wrapping_add(1);
                            let at = r[11];
                            (*ctx).n = (sum >> 31) as u8;
                            (*ctx).z = (sum == 0) as u8;
                            (*ctx).c = carry as u8;
                            (*ctx).v = (((low ^ sum) & (step ^ sum)) >> 31 != 0) as u8;
                            set_word(ctx, at, sum);
                            set_word(ctx, at + 4, above);
                        }
                    }
                    0x0010_0430 => {
                        let r = &mut (*ctx).r;
                        (r[0], r[4], r[1], r[2], r[3]) = (u32::MAX, u32::MAX, r[8], 1, 0);
                    }
                    0x0010_0448 => (*ctx).r[0] = (*ctx).r[5],
                    0x0010_0480 => (*ctx).r[14] = 0x0010_0484,
                    0x0010_0484 => {
                        (*ctx).r[7] = (*ctx).r[0];
                        (*ctx).r[14] = 0x0010_048C;
                    }
                    0x0010_048C => {
                        let r = &mut (*ctx).r;
                        let (low, high) = (word_at(ctx, r[11]).unwrap(), word_at(ctx, r[11] + 4).unwrap());
                        let (below, borrow) = r[0].overflowing_sub(low);
                        let (part, first) = r[1].overflowing_sub(high);
                        let (above, second) = part.overflowing_sub(borrow as u32);
                        (r[2], r[3]) = (below, above);
                        (*ctx).n = (above >> 31) as u8;
                        (*ctx).z = (above == 0) as u8;
                        (*ctx).c = !(first || second) as u8;
                        (*ctx).v = (((r[1] ^ high) & (r[1] ^ above)) >> 31 != 0) as u8;
                        if (*ctx).c != 0 {
                            next = 0x0010_04C8;
                        }
                    }
                    0x0010_04A0 => {
                        let r = &mut (*ctx).r;
                        (r[0], r[4], r[1], r[2], r[3]) = (u32::MAX, u32::MAX, r[8], 1, 0);
                    }
                    0x0010_04B8 => (*ctx).r[0] = (*ctx).r[5],
                    0x0010_04C0 => set_word(ctx, (*ctx).r[11] + 12, (*ctx).r[7]),
                    0x0010_04C8 => {
                        let r = &mut (*ctx).r;
                        let (low, step) = (r[0], r[6]);
                        let (sum, carry) = low.overflowing_add(step);
                        let above = r[1].wrapping_add(carry as u32);
                        (r[2], r[3]) = (sum, above);
                        r[9] = r[9].wrapping_add(1);
                        let at = r[11];
                        (*ctx).n = (sum >> 31) as u8;
                        (*ctx).z = (sum == 0) as u8;
                        (*ctx).c = carry as u8;
                        (*ctx).v = (((low ^ sum) & (step ^ sum)) >> 31 != 0) as u8;
                        set_word(ctx, at, sum);
                        set_word(ctx, at + 4, above);
                    }
                    0x0010_0500 => {
                        let sp = (*ctx).r[13] - 4;
                        set_word(ctx, sp, (*ctx).r[14]);
                        (*ctx).r[13] = sp;
                        (*ctx).r[14] = 0x0010_0508;
                    }
                    0x0010_0508 => {
                        let sp = (*ctx).r[13];
                        next = word_at(ctx, sp).unwrap();
                        (*ctx).r[13] = sp + 4;
                    }
                    0x0010_0514 => next = (*ctx).r[14],
                    0x0010_0544 => {
                        let r = &mut (*ctx).r;
                        let (low, high) = (word_at(ctx, r[11]).unwrap(), word_at(ctx, r[11] + 4).unwrap());
                        let (below, borrow) = r[0].overflowing_sub(low);
                        let (part, first) = r[1].overflowing_sub(high);
                        let (above, second) = part.overflowing_sub(borrow as u32);
                        (r[2], r[3]) = (below, above);
                        (*ctx).n = (above >> 31) as u8;
                        (*ctx).z = (above == 0) as u8;
                        (*ctx).c = !(first || second) as u8;
                        (*ctx).v = (((r[1] ^ high) & (r[1] ^ above)) >> 31 != 0) as u8;
                        if (*ctx).c != 0 {
                            next = 0x0010_0560;
                        }
                    }
                    0x0010_0558 => set_word(ctx, (*ctx).r[11] + 12, (*ctx).r[0]),
                    0x0010_0560 => {
                        let r = &mut (*ctx).r;
                        let (low, step) = (word_at(ctx, r[11] + 12).unwrap(), r[6]);
                        let (sum, carry) = low.overflowing_add(step);
                        let above = r[1].wrapping_add(carry as u32);
                        (r[2], r[3]) = (sum, above);
                        r[9] = r[9].wrapping_add(1);
                        let at = r[11];
                        (*ctx).n = (sum >> 31) as u8;
                        (*ctx).z = (sum == 0) as u8;
                        (*ctx).c = carry as u8;
                        (*ctx).v = (((low ^ sum) & (step ^ sum)) >> 31 != 0) as u8;
                        set_word(ctx, at, sum);
                        set_word(ctx, at + 4, above);
                    }
                    0x0010_03C4 => {
                        let at = (*ctx).r[11] + 8;
                        set_word(ctx, at, word_at(ctx, at).unwrap().wrapping_add(1));
                        (*ctx).r[2] = 0;
                    }
                    _ => {}
                }
                if let Some(number) = svc {
                    (*ctx).r[15] = next;
                    if !IN_PLACE {
                        (*ctx).svc = number;
                        (*ctx).exit = recomp_abi::EXIT_SVC;
                        return recomp_abi::STOPPED;
                    }
                    let held = (*ctx).budget > (*ctx).held_floor;
                    if number == 0x28 && (*ctx).tick_at == next && (*ctx).budget > (*ctx).tick_floor {
                        let tick = (*ctx).tick_end - (*ctx).budget as i64 as u64;
                        answered(ctx, next);
                        (*ctx).budget -= (*ctx).tick_cost;
                        (*ctx).ticks += 1;
                        (*ctx).r[0] = tick as u32;
                        (*ctx).r[1] = (tick >> 32) as u32;
                        TICKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    } else if number == 0x25
                        && (*ctx).wait_at == next
                        && held
                        && (*ctx).r[2] == 1
                        && word_at(ctx, (*ctx).r[1]) == Some((*ctx).held)
                    {
                        answered(ctx, next);
                        (*ctx).holding += 1;
                        (*ctx).r[0] = 0;
                        (*ctx).r[1] = 0;
                        HELD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    } else if number == 0x14 && (*ctx).release_at == next && held && (*ctx).r[0] == (*ctx).held && (*ctx).holding != 0 {
                        answered(ctx, next);
                        (*ctx).holding -= 1;
                        (*ctx).r[0] = 0;
                        HELD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    } else {
                        ((*(*ctx).host).svc)(ctx, number);
                        if (*ctx).exit != 0 {
                            return recomp_abi::STOPPED;
                        }
                    }
                }
                at = next;
            }
        }
    }

    fn polling_system(in_place: bool, threads: &[(u32, u32, u32)], timer: Option<u32>) -> System {
        use memory::{MemoryState, Permission};
        let mut system = System::new(Config { clock: Some(0), ..Config::default() });
        let block = system.memory.phys.allocate(memory::MemoryRegion::Application, 0x1000).unwrap();
        system.memory.map(0x0010_0000, block.addr, 0x1000, Permission::RW | Permission::EXECUTE, MemoryState::Code);
        for (address, code) in [(0x0010_0000, &POLLING[..]), (0x0010_0040, &TICKING[..]), (0x0010_0060, &LOCKING[..]), (0x0010_0100, &HOLDING[..]), (0x0010_0180, &TIMING[..]), (0x0010_0200, &WAITING[..]), (0x0010_0280, &NESTING[..]), (0x0010_0300, &SCHEDULING[..]), (0x0010_0380, &POSTING[..]), (0x0010_03C0, &TALLYING[..]), (0x0010_0400, &LEAVING[..]), (0x0010_0480, &TWICE[..]), (0x0010_0500, &TICKER[..]), (0x0010_0540, &SETTLING[..])] {
            for (index, word) in code.iter().enumerate() {
                system.memory.write32(address + index as u32 * 4, *word);
            }
        }
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x13);
        let mutex = system.cpu.regs[1];
        system.memory.write32(MUTEX_HANDLE_AT, mutex);
        if let Some(interval) = timer {
            system.cpu.regs[1] = 1;
            kernel::svc::dispatch(&mut system, 0x1A);
            let regs = &mut system.cpu.regs;
            (regs[0], regs[2], regs[3], regs[1], regs[4]) = (regs[1], interval, 0, interval, 0);
            kernel::svc::dispatch(&mut system, 0x1B);
        }
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x1A);
        let set = system.cpu.regs[1];
        for (index, &(entry, sleep, priority)) in threads.iter().enumerate() {
            let stack = 0x0010_0F00 - index as u32 * 0x100;
            let id = system.kernel.create_thread(format!("thread {index}"), entry, stack, 0, priority, 0);
            system.map_tls_page(id);
            let regs = &mut system.kernel.thread_mut(id).context.regs;
            regs[5] = mutex;
            regs[6] = sleep;
            regs[8] = MUTEX_HANDLE_AT;
            regs[10] = set;
            regs[11] = TARGETS_AT + index as u32 * 16;
        }
        system.kernel.schedule(&mut system.cpu, 0);
        let code: recomp_abi::Code = if in_place { polling::<true> } else { polling::<false> };
        let addresses = [
            0x0010_0000, 0x0010_0004, 0x0010_0020, 0x0010_0024, 0x0010_002C, 0x0010_0038, 0x0010_0040, 0x0010_0044, 0x0010_0060,
            0x0010_007C, 0x0010_0088, 0x0010_008C, 0x0010_0098, 0x0010_00A0, 0x0010_0100, 0x0010_011C, 0x0010_0128, 0x0010_0130,
            0x0010_013C, 0x0010_0144, 0x0010_0180, 0x0010_0198, 0x0010_019C, 0x0010_01A4, 0x0010_0200, 0x0010_0210,
            0x0010_0280, 0x0010_0284, 0x0010_029C, 0x0010_02A8, 0x0010_02AC, 0x0010_02B0, 0x0010_02B8, 0x0010_02C0,
            0x0010_0300, 0x0010_0304, 0x0010_031C, 0x0010_0334, 0x0010_033C, 0x0010_0344, 0x0010_0380, 0x0010_038C,
            0x0010_0390, 0x0010_03C0, 0x0010_03C4, 0x0010_0400, 0x0010_0404, 0x0010_0430, 0x0010_0448, 0x0010_0450,
            0x0010_0480, 0x0010_0484, 0x0010_048C, 0x0010_04A0, 0x0010_04B8, 0x0010_04C0, 0x0010_04C8, 0x0010_0500, 0x0010_0508,
            0x0010_0510, 0x0010_0514, 0x0010_0540, 0x0010_0544, 0x0010_0558, 0x0010_0560,
        ];
        let entries: &'static [recomp_abi::Entry] = Box::leak(Box::from(addresses.map(|address| recomp_abi::Entry { address, code })));
        let abi = if in_place { recomp_abi::ABI } else { recomp_abi::OLDEST_ABI };
        let linked = unsafe { recompiled::Linked::new(0, abi, entries.as_ptr().cast(), entries.len() as u32, std::ptr::null(), 0) };
        system.recompiled = Some(recompiled::Library::linked(&linked).unwrap());
        system
    }

    fn the_same_both_ways(threads: &[(u32, u32, u32)], timer: Option<u32>) -> (u64, u64, u32) {
        let mut systems = [polling_system(false, threads, timer), polling_system(true, threads, timer)];
        let [steps, in_place] = &mut systems;
        for frame in 0..6 {
            assert_eq!(steps.run_frame(), FrameOutcome::Completed);
            assert_eq!(in_place.run_frame(), FrameOutcome::Completed);
            assert_eq!(in_place.cpu.cycles, steps.cpu.cycles, "{threads:x?} {timer:?} frame {frame}");
            assert_eq!(in_place.history, steps.history, "{threads:x?} {timer:?} frame {frame}");
            assert!(in_place.save_state().unwrap() == steps.save_state().unwrap(), "{threads:x?} {timer:?} elsewhere at frame {frame}");
        }
        let rounds = steps.kernel.threads.iter().map(|thread| thread.context.regs[9]).chain([steps.cpu.regs[9]]);
        assert_eq!(steps.recompiled.as_ref().unwrap().in_place(), 0);
        assert_eq!(steps.spin.skipped, 0);
        (in_place.recompiled.as_ref().unwrap().in_place(), in_place.spin.skipped, rounds.max().unwrap())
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
        for case in 0..60 {
            let mut threads: Vec<(u32, u32, u32)> = (0..1 + case % 3)
                .map(|_| {
                    let entry = pick(&[0x0010_0000, 0x0010_0000, 0x0010_0040, 0x0010_0060, 0x0010_0100, 0x0010_0280, 0x0010_0280]);
                    (entry, pick(&[0, 0, 900, 13_000, 50_000, 400_000]), pick(&[0x2F, 0x30, 0x30, 0x31]))
                })
                .collect();
            if case % 5 == 4 {
                threads.push((0x0010_0200, 0, pick(&[0x2F, 0x30, 0x31])));
                threads.push((0x0010_0180, pick(&[2_000, 20_000, 60_000]), pick(&[0x30, 0x31])));
            }
            let timer = (case % 4 == 3).then(|| pick(&[70_000, 300_000, 2_000_000]));
            let (in_place, _, rounds) = the_same_both_ways(&threads, timer);
            assert!(rounds > 100, "{threads:x?} went round");
            ran_in_place += in_place;
        }
        assert!(ran_in_place > 100_000, "{ran_in_place} svcs ran in place");
        let mut skipped = 0;
        for (threads, timer) in [
            (&[(0x0010_0300, 13_000, 0x30)][..], None),
            (&[(0x0010_0300, 50_000, 0x30)], None),
            (&[(0x0010_0300, 400_000, 0x30)], None),
            (&[(0x0010_0300, 2_000_000, 0x30)], None),
            (&[(0x0010_0300, 900, 0x30)], None),
            (&[(0x0010_0300, 400_000, 0x31), (0x0010_0000, 400_000, 0x30)], None),
            (&[(0x0010_0300, 2_000_000, 0x31), (0x0010_0000, 50_000, 0x2F)], None),
            (&[(0x0010_0300, 50_000, 0x30), (0x0010_0200, 0, 0x2F), (0x0010_0180, 20_000, 0x31)], None),
            (&[(0x0010_0300, 400_000, 0x30), (0x0010_0300, 400_000, 0x30)], None),
            (&[(0x0010_0300, 300_000, 0x30), (0x0010_0300, 2_000_000, 0x31)], None),
            (&[(0x0010_0300, 400_000, 0x30)], Some(300_000)),
            (&[(0x0010_0300, 2_000_000, 0x30)], Some(70_000)),
            (&[(0x0010_0300, 2_000_000, 0x31), (0x0010_0380, 1_000_000, 0x30)], None),
            (&[(0x0010_0300, 400_000, 0x31), (0x0010_0380, 3_000_000, 0x30)], None),
            (&[(0x0010_0400, 50_000, 0x30)], None),
            (&[(0x0010_0400, 2_000_000, 0x30)], None),
            (&[(0x0010_0400, 400_000, 0x31), (0x0010_0000, 400_000, 0x30)], None),
            (&[(0x0010_0400, 2_000_000, 0x31), (0x0010_0380, 1_000_000, 0x30)], None),
            (&[(0x0010_0480, 50_000, 0x30)], None),
            (&[(0x0010_0480, 2_000_000, 0x30)], None),
            (&[(0x0010_0480, 400_000, 0x31), (0x0010_0000, 400_000, 0x30)], None),
            (&[(0x0010_0480, 2_000_000, 0x31), (0x0010_0380, 1_000_000, 0x30)], None),
            (&[(0x0010_0540, 50_000, 0x30)], None),
            (&[(0x0010_0540, 400_000, 0x30)], None),
            (&[(0x0010_0540, 2_000_000, 0x30)], None),
            (&[(0x0010_0540, 400_000, 0x31), (0x0010_0380, 3_000_000, 0x30)], None),
            (&[(0x0010_03C0, 0, 0x30)], None),
            (&[(0x0010_03C0, 0, 0x31), (0x0010_0000, 400_000, 0x30)], None),
        ] {
            let (_, skips, _) = the_same_both_ways(threads, timer);
            skipped += skips;
        }
        assert!(skipped > 1_000_000, "{skipped} cycles of turns skipped");
        let ticked = TICKED.load(std::sync::atomic::Ordering::Relaxed);
        assert!(ticked > 50_000, "the code read {ticked} ticks itself");
        let held = HELD.load(std::sync::atomic::Ordering::Relaxed);
        assert!(held > 50_000, "the code took and let go of the mutex {held} times itself");
    }

    fn steps_to(system: &mut System, tick: u64, steps: usize) -> usize {
        (0..steps).take_while(|_| {
            system.step(None);
            system.cpu.cycles < tick
        }).count() + 1
    }

    #[test]
    fn a_thread_spinning_alone_skips_to_the_next_event() {
        let mut system = System::new(Config::default());
        one_spinning_thread(&mut system);
        let audio = system.next_audio_frame;
        assert!(steps_to(&mut system, audio, 40_000) < 20_000, "skipped");
        assert_eq!(system.cpu.cycles, audio, "to the audio frame, not past it");
        assert!(system.idle.skipped > 0);
    }

    #[test]
    fn native_code_cutting_a_watch_short_delays_the_next_one() {
        let mut system = System::new(Config::default());
        one_spinning_thread(&mut system);
        system.step(None);
        assert!(system.memory.logging_writes(), "watching");
        system.ran_recompiled();
        assert!(!system.memory.logging_writes());
        assert!(!system.idle.due(system.cpu.cycles), "not again at once");
    }

    #[test]
    fn a_spin_is_still_skipped_after_native_code_cut_many_watches() {
        let mut system = System::new(Config::default());
        one_spinning_thread(&mut system);
        for _ in 0..100 {
            system.cpu.cycles += 1 << 16;
            system.next_audio_frame = system.cpu.cycles + (1 << 22);
            system.next_frame_boundary = system.next_audio_frame;
            system.step(None);
            assert!(system.memory.logging_writes(), "watching");
            system.ran_recompiled();
        }
        let audio = system.next_audio_frame;
        assert!(steps_to(&mut system, audio, 100_000) < 80_000, "skipped");
        assert!(system.idle.skipped > 0);
    }

    #[test]
    fn loading_a_state_starts_the_idle_watches_over() {
        let mut system = System::new(Config::default());
        one_spinning_thread(&mut system);
        let state = system.save_state().unwrap();
        system.cpu.cycles += 1 << 40;
        system.idle_interrupted(true);
        system.load_state(&state).unwrap();
        assert!(system.idle.due(system.cpu.cycles));
    }

    #[test]
    fn a_loop_that_counts_is_not_skipped() {
        let mut system = System::new(Config::default());
        one_thread_running(&mut system, &[0xE590_1000, 0xE281_1001, 0xE580_1000, 0xEAFF_FFFB]);
        for _ in 0..40_000 {
            system.step(None);
        }
        assert_eq!(system.idle.skipped, 0);
        assert_eq!(system.memory.read32(0x0010_0800), 10_000, "every turn counted");
    }

    #[test]
    fn a_loop_that_puts_back_what_it_wrote_is_skipped() {
        let mut system = System::new(Config::default());
        let code = [0xE590_1000, 0xE281_1001, 0xE580_1000, 0xE241_1001, 0xE580_1000, 0xE92D_4010, 0xE8BD_4010, 0xEAFF_FFF7];
        one_thread_running(&mut system, &code);
        system.memory.write32(0x0010_0800, 7);
        let audio = system.next_audio_frame;
        assert!(steps_to(&mut system, audio, 40_000) < 20_000, "skipped");
        assert_eq!(system.memory.read32(0x0010_0800), 7);
    }

    #[test]
    fn a_skip_stops_where_a_sleeping_thread_wakes() {
        let mut system = System::new(Config::default());
        one_spinning_thread(&mut system);
        let sleeper = system.kernel.create_thread("sleeper", 0x0010_0000, 0x0010_0E00, 0, 0x20, 0);
        system.map_tls_page(sleeper);
        let thread = system.kernel.thread_mut(sleeper);
        thread.status = ThreadStatus::Sleeping;
        thread.wakeup_at = Some(20_000);
        let steps = (0..40_000).take_while(|_| {
            system.step(None);
            system.kernel.current_thread != Some(sleeper)
        });
        assert!(steps.count() < 20_000, "skipped");
        assert!((20_000..20_008).contains(&system.cpu.cycles), "woke at {}", system.cpu.cycles);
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
    fn the_right_eye_shows_only_while_the_title_asks_for_3d() {
        let mut system = System::new(Config::default());
        let config = &mut system.gpu.framebuffers[0];
        config.address_a_left = 0x1830_0000;
        config.address_a_right = 0x1834_6500;
        for (format, right) in [(0x20, true), (0x60, false), (0x40, false), (0x00, false)] {
            system.gpu.framebuffers[0].format = 0x0300 | format | 1;
            assert_eq!(system.draws_in_3d(), right, "format 0x{format:X}");
        }
        system.gpu.framebuffers[0].address_a_right = 0;
        system.gpu.framebuffers[0].format = 0x0321;
        assert!(!system.draws_in_3d(), "no buffer for the right eye");
        system.set_slider_3d(0.5);
        let page = system.memory.phys.shared_page_mut();
        assert_eq!((f32::from_le_bytes(page[0x80..0x84].try_into().unwrap()), page[0x84]), (0.5, 0), "the LED not forced off");
    }

    #[test]
    fn a_zero_sleep_with_nobody_else_ready_does_not_schedule() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        system.kernel.reschedule_pending = false;
        system.cpu.regs[0] = 0;
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x0A);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::Running, "it keeps the core");
        assert!(!system.kernel.reschedule_pending, "no pass is due");
        assert_eq!(system.cpu.regs[0], 0);
    }

    #[test]
    fn a_zero_sleep_with_another_ready_steps_aside() {
        let mut system = System::new(Config::default());
        let first = one_spinning_thread(&mut system);
        let second = system.kernel.create_thread("second", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        system.map_tls_page(second);
        system.kernel.thread_mut(second).status = ThreadStatus::Ready;
        system.cpu.regs[0] = 0;
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x0A);
        assert_eq!(system.kernel.thread(first).status, ThreadStatus::Sleeping, "it steps aside");
        assert!(system.kernel.reschedule_pending, "the ready thread gets a pass");
    }

    #[test]
    fn a_zero_sleep_wakes_a_thread_that_is_due() {
        let mut system = System::new(Config::default());
        let first = one_spinning_thread(&mut system);
        let second = system.kernel.create_thread("second", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        system.map_tls_page(second);
        let thread = system.kernel.thread_mut(second);
        thread.status = ThreadStatus::Sleeping;
        thread.wakeup_at = Some(system.cpu.cycles);
        system.kernel.reschedule_pending = false;
        system.cpu.regs[0] = 0;
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x0A);
        assert_eq!(system.kernel.thread(first).status, ThreadStatus::Sleeping, "it steps aside for the pass");
        assert!(system.kernel.reschedule_pending, "the sleeper due gets a pass");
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

    fn ask_srv(system: &mut System, id: ThreadId) {
        let port = system.kernel.objects.insert(KObject::ClientPort("srv:".into()));
        let handle = system.kernel.handles.create(&mut system.kernel.objects, port, "srv:");
        let buffer = system.kernel.thread(id).tls + 0x80;
        system.memory.write32(buffer, 0x0001_0002);
        system.memory.write32(buffer + 4, 0x20);
        system.cpu.regs[0] = handle;
        kernel::svc::dispatch(system, 0x32);
        assert_eq!((system.cpu.regs[0], system.memory.read32(buffer + 4)), (0, 0), "answered");
    }

    #[test]
    fn a_request_with_no_thread_below_keeps_running() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        ask_srv(&mut system, id);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::Running, "running on");
    }

    #[test]
    fn a_request_waits_when_request_wait_idle_is_on() {
        let mut system = System::new(Config { request_wait_idle: true, ..Config::default() });
        let id = one_spinning_thread(&mut system);
        ask_srv(&mut system, id);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::Sleeping, "waiting for the reply");
    }

    #[test]
    fn a_signal_wakes_its_waiter_among_many_ended_threads() {
        let mut system = System::new(Config::default());
        let id = one_spinning_thread(&mut system);
        let ended: Vec<ThreadId> = (0..2000).map(|_| system.kernel.create_thread("gone", 0x0010_0000, 0x0010_0F00, 0, 0x30, 0)).collect();
        for gone in ended {
            system.kernel.end_thread(gone);
        }
        system.cpu.regs[1] = 0;
        kernel::svc::dispatch(&mut system, 0x17);
        let event = system.cpu.regs[1];
        wait_on(&mut system, event);
        assert_eq!(system.kernel.thread(id).status, ThreadStatus::WaitSync);
        let object = system.kernel.resolve(event).unwrap();
        system.kernel.signal_event(object);
        runs_again(&mut system, id);

        for _ in 0..3 {
            system.cpu.regs[1] = 0;
            kernel::svc::dispatch(&mut system, 0x1A);
            let timer = system.cpu.regs[1];
            system.cpu.regs[0] = timer;
            kernel::svc::dispatch(&mut system, 0x23);
        }
        system.kernel.schedule(&mut system.cpu, 1);
        let mut listed = system.kernel.timers.clone();
        listed.sort_by_key(|object| object.0);
        listed.dedup();
        assert_eq!(listed.len(), system.kernel.timers.len(), "none twice");
        assert!(system.kernel.timers.len() <= 1, "closed ones gone");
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
}

pub fn interpreted_percent(before: (u64, u64), now: (u64, u64)) -> f64 {
    let total = now.1.saturating_sub(before.1);
    now.0.saturating_sub(before.0).min(total) as f64 * 100.0 / total.max(1) as f64
}

#[cfg(test)]
mod interpreted_share_tests {
    #[test]
    fn the_share_is_of_the_window_and_counts_going_back_give_zero() {
        use super::interpreted_percent;
        assert_eq!(interpreted_percent((100, 1000), (310, 2000)), 21.0);
        assert_eq!(interpreted_percent((310, 2000), (310, 2000)), 0.0);
        assert_eq!(interpreted_percent((310, 2000), (100, 1000)), 0.0);
    }
}
