use serde::{Deserialize, Serialize};

use zakuro_common::VAddr;
use zakuro_cpu::{Cpu, Psr};

use super::object::ObjectId;

pub type ThreadId = u32;

pub const CPU_CLOCK_HZ: u64 = 268_111_856;

pub const fn nanos_to_ticks(nanos: u64) -> u64 {
    (nanos / 1_000_000_000) * CPU_CLOCK_HZ + (nanos % 1_000_000_000) * CPU_CLOCK_HZ / 1_000_000_000
}

pub const fn ticks_to_nanos(ticks: u64) -> u64 {
    (ticks / CPU_CLOCK_HZ) * 1_000_000_000 + (ticks % CPU_CLOCK_HZ) * 1_000_000_000 / CPU_CLOCK_HZ
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadContext {
    pub regs: [u32; 16],
    pub cpsr: Psr,
    pub vfp_regs: [u32; 32],
    pub fpscr: u32,
    pub fpexc: u32,
    pub tls_pointer: u32,
}

impl ThreadContext {
    pub fn new(entry: VAddr, stack_top: VAddr, arg: u32, tls: VAddr) -> ThreadContext {
        let mut regs = [0u32; 16];
        regs[0] = arg;
        regs[13] = stack_top;
        regs[15] = entry & !1;
        regs[14] = THREAD_EXIT_MAGIC;

        let cpsr = Psr {
            thumb: entry & 1 != 0,
            ..Psr::default()
        };

        ThreadContext {
            regs,
            cpsr,
            vfp_regs: [0; 32],
            fpscr: 0x03C0_0000,
            fpexc: 1 << 30,
            tls_pointer: tls,
        }
    }

    pub fn save_from(&mut self, cpu: &Cpu) {
        self.regs = cpu.regs;
        self.cpsr = cpu.cpsr;
        self.vfp_regs = cpu.vfp.regs;
        self.fpscr = cpu.vfp.fpscr;
        self.fpexc = cpu.vfp.fpexc;
        self.tls_pointer = cpu.cp15.thread_id_ro;
    }

    pub fn restore_to(&self, cpu: &mut Cpu) {
        cpu.regs = self.regs;
        cpu.cpsr = self.cpsr;
        cpu.vfp.regs = self.vfp_regs;
        cpu.vfp.fpscr = self.fpscr;
        cpu.vfp.fpexc = self.fpexc;
        cpu.cp15.thread_id_ro = self.tls_pointer;
        cpu.exclusive_addr = None;
    }
}

pub const THREAD_EXIT_MAGIC: u32 = 0xFFFF_FFF0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThreadStatus {
    Running,
    Ready,
    Sleeping,
    WaitSync,
    WaitArbiter,
    Dormant,
    Dead,
}

impl ThreadStatus {
    pub fn is_blocked(self) -> bool {
        matches!(
            self,
            ThreadStatus::Sleeping | ThreadStatus::WaitSync | ThreadStatus::WaitArbiter
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Thread {
    pub id: ThreadId,
    pub name: String,
    pub context: ThreadContext,
    pub priority: u32,
    pub base_priority: u32,
    pub status: ThreadStatus,

    pub entry: VAddr,
    pub stack_top: VAddr,
    pub tls: VAddr,
    pub processor_id: i32,

    pub wait_objects: Vec<ObjectId>,
    pub wait_all: bool,
    pub wakeup_at: Option<u64>,
    pub running_since: u64,
    pub waited: bool,
    pub spin: ([u32; 17], u32),
    pub wait_address: Option<VAddr>,
    pub wait_result: Option<WaitResult>,
    pub wait_syscall: Option<WaitSyscall>,

    pub guest_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitSyscall {
    WaitSynchronization1,
    WaitSynchronizationN,
    ArbitrateAddress,
    SleepThread,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitResult {
    Signaled(usize),
    TimedOut,
}

impl Thread {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: ThreadId,
        name: impl Into<String>,
        entry: VAddr,
        stack_top: VAddr,
        arg: u32,
        priority: u32,
        tls: VAddr,
        processor_id: i32,
    ) -> Thread {
        Thread {
            id,
            name: name.into(),
            context: ThreadContext::new(entry, stack_top, arg, tls),
            priority,
            base_priority: priority,
            status: ThreadStatus::Ready,
            entry,
            stack_top,
            tls,
            processor_id,
            wait_objects: Vec::new(),
            wait_all: false,
            wakeup_at: None,
            running_since: 0,
            waited: true,
            spin: ([0; 17], 0),
            wait_address: None,
            wait_result: None,
            wait_syscall: None,
            guest_id: id,
        }
    }

    pub fn is_runnable(&self) -> bool {
        matches!(self.status, ThreadStatus::Ready | ThreadStatus::Running)
    }

    pub fn clear_wait(&mut self) {
        self.wait_objects.clear();
        self.wait_all = false;
        self.wakeup_at = None;
        self.wait_address = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_conversion_round_trips() {
        for nanos in [0u64, 1_000, 1_000_000, 1_000_000_000, 16_666_666] {
            let ticks = nanos_to_ticks(nanos);
            let back = ticks_to_nanos(ticks);
            assert!(
                back.abs_diff(nanos) < 10,
                "{nanos} ns -> {ticks} ticks -> {back} ns"
            );
        }
    }

    #[test]
    fn one_second_is_the_clock_rate() {
        assert_eq!(nanos_to_ticks(1_000_000_000), CPU_CLOCK_HZ);
    }
}
