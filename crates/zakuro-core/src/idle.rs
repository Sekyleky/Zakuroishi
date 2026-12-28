use zakuro_cpu::Snapshot;

use crate::kernel::thread::ThreadId;
use crate::System;

const QUIET: u64 = 2048;
const LONGEST_TURN: u32 = 4096;
const RETRY: u64 = 65_536;
const MOST_RETRY: u64 = 2 * 1024 * 1024;
const SHARED: u64 = 4096;
const STACK_SCRATCH: u32 = 0x800;

pub struct IdleLoops {
    watch: Option<Watch>,
    next_check: u64,
    retry: u64,
    pub skipped: u64,
}

impl IdleLoops {
    pub fn new(on: bool) -> IdleLoops {
        IdleLoops { watch: None, next_check: if on { 0 } else { u64::MAX }, retry: 0, skipped: 0 }
    }

    #[inline(always)]
    pub(crate) fn due(&self, now: u64) -> bool {
        now >= self.next_check || self.watch.is_some()
    }
}

struct Watch {
    thread: ThreadId,
    pc: u32,
    core: Snapshot,
    steps: u32,
    again: bool,
}

impl System {
    pub(crate) fn idle_until(&mut self, deadline: Option<u64>) -> Option<u64> {
        let thread = self.kernel.current_thread?;
        let now = self.cpu.cycles;
        let Some(watch) = &mut self.idle.watch else {
            if self.kernel.others_runnable() {
                self.idle.next_check = now + SHARED;
            } else {
                self.idle.watch = Some(Watch { thread, pc: self.cpu.regs[15], core: self.cpu.snapshot(), steps: 0, again: false });
                self.memory.log_writes();
            }
            return None;
        };
        watch.steps += 1;
        if watch.thread != thread || watch.steps > LONGEST_TURN {
            self.give_up_watching();
            return None;
        }
        if self.cpu.regs[15] != watch.pc {
            return None;
        }
        let core = self.cpu.snapshot();
        if core != watch.core {
            if !watch.again {
                watch.again = true;
                watch.core = core;
                self.memory.log_writes();
            }
            return None;
        }
        let sp = self.cpu.regs[13];
        if !self.memory.writes_undone(sp.saturating_sub(STACK_SCRATCH)..sp) {
            return None;
        }
        self.idle.watch = None;
        self.memory.stop_logging_writes();
        self.idle.retry = 0;
        self.idle.next_check = now;
        if self.kernel.others_runnable() {
            return None;
        }
        let mut until = self.next_frame_boundary.min(self.next_audio_frame);
        if let Some(deadline) = deadline {
            until = until.min(deadline);
        }
        if let Some(event) = self.kernel.next_event() {
            until = until.min(event);
        }
        if until <= now {
            self.kernel.reschedule_pending = true;
            return None;
        }
        self.idle.skipped += until - now;
        Some(until)
    }

    fn give_up_watching(&mut self) {
        self.idle.watch = None;
        self.memory.stop_logging_writes();
        self.idle.retry = (self.idle.retry * 2).clamp(RETRY, MOST_RETRY);
        self.idle.next_check = self.cpu.cycles + self.idle.retry;
    }

    pub(crate) fn idle_outrun(&mut self) {
        if self.idle.watch.take().is_some() {
            self.memory.stop_logging_writes();
            self.idle.next_check = self.cpu.cycles + RETRY;
        }
    }

    pub(crate) fn idle_interrupted(&mut self, busy: bool) {
        if self.idle.watch.take().is_some() {
            self.memory.stop_logging_writes();
        }
        if busy {
            self.idle.next_check = self.idle.next_check.max(self.cpu.cycles + QUIET);
        }
    }
}
