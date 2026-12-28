use zakuro_common::memory_map::*;
use zakuro_common::result::errors;
use zakuro_common::VAddr;
use zakuro_cpu::Bus;

use super::object::{KObject, ObjectId, CURRENT_THREAD};
use super::sync::{self, ArbitrationType, ResetType};
use super::thread::{nanos_to_ticks, ThreadStatus, WaitResult, WaitSyscall, THREAD_EXIT_MAGIC};
use crate::memory::{MemoryState, Permission};
use crate::System;

const MEMOP_FREE: u32 = 1;
const MEMOP_RESERVE: u32 = 2;
const MEMOP_ALLOC: u32 = 3;
const MEMOP_MAP: u32 = 4;
const MEMOP_UNMAP: u32 = 5;
const MEMOP_PROTECT: u32 = 6;
const MEMOP_OP_MASK: u32 = 0xFF;
const MEMOP_LINEAR_FLAG: u32 = 0x1_0000;

fn invalid_handle(system: &mut System, handle: u32, what: &str) -> u32 {
    log::warn!(
        "{what}: handle 0x{handle:X} does not exist (called from 0x{:08X})",
        system.cpu.current_pc()
    );
    errors::INVALID_HANDLE.0
}

pub fn in_place(number: u32) -> bool {
    matches!(number, 0x02 | 0x0A..=0x0C | 0x11 | 0x13..=0x1D | 0x21..=0x25 | 0x27..=0x2B | 0x35 | 0x37..=0x3A | 0x3D | 0x52..=0x56)
}

pub fn dispatch(system: &mut System, number: u32) {
    if !crate::dual::any_active() {
        return run(system, number);
    }
    let (changes, event) = (system.kernel.threads.changes, system.kernel.next_event());
    run(system, number);
    if system.kernel.threads.changes != changes || system.kernel.reschedule_pending || system.kernel.next_event() != event {
        crate::dual::touched();
    }
}

fn run(system: &mut System, number: u32) {
    if log::log_enabled!(log::Level::Trace) {
        let thread = system
            .kernel
            .current()
            .map_or("?".to_owned(), |t| t.name.clone());
        log::trace!(
            "[{thread}] svc 0x{number:02X} r0={:08X} r1={:08X} r2={:08X} r3={:08X} @0x{:08X} lr 0x{:08X}",
            system.cpu.regs[0],
            system.cpu.regs[1],
            system.cpu.regs[2],
            system.cpu.regs[3],
            system.cpu.current_pc(),
            system.cpu.regs[14],
        );
    }
    match number {
        0x01 => control_memory(system),
        0x02 => query_memory(system),
        0x03 => exit_process(system),
        0x08 => create_thread(system),
        0x09 => exit_thread(system),
        0x0A => sleep_thread(system),
        0x0B => get_thread_priority(system),
        0x0C => set_thread_priority(system),
        0x11 => system.cpu.regs[0] = system.kernel.core as u32,
        0x13 => create_mutex(system),
        0x14 => release_mutex(system),
        0x15 => create_semaphore(system),
        0x16 => release_semaphore(system),
        0x17 => create_event(system),
        0x18 => signal_event(system),
        0x19 => clear_event(system),
        0x1A => create_timer(system),
        0x1B => set_timer(system),
        0x1C => cancel_timer(system),
        0x1D => clear_timer(system),
        0x1E => create_memory_block(system),
        0x1F => map_memory_block(system),
        0x20 => unmap_memory_block(system),
        0x21 => create_address_arbiter(system),
        0x22 => arbitrate_address(system),
        0x23 => close_handle(system),
        0x24 => wait_synchronization1(system),
        0x25 => wait_synchronization_n(system),
        0x27 => duplicate_handle(system),
        0x28 => get_system_tick(system),
        0x29 => get_handle_info(system),
        0x2A => get_system_info(system),
        0x2B => get_process_info(system),
        0x2D => connect_to_port(system),
        0x32 => send_sync_request(system),
        0x33 => open_process(system),
        0x35 => get_process_id(system),
        0x37 => get_thread_id(system),
        0x38 => get_resource_limit(system),
        0x39 => get_resource_limit_limit_values(system),
        0x3A => get_resource_limit_current_values(system),
        0x3B => system.cpu.regs[0] = 0xF8C0_07F4,
        0x3C => svc_break(system),
        0x3D => output_debug_string(system),
        0x52..=0x54 => {
            let (addr, len) = (system.cpu.regs[1], system.cpu.regs[2]);
            match number {
                0x52 => system.sync_gpu_from(addr, len, "invalidate"),
                _ => zakuro_gpu::journal::note(addr, len),
            }
            system.cpu.regs[0] = 0;
        }
        0x55 | 0x56 => {
            system.cpu.regs[0] = 0;
        }
        0x70 => control_process_memory(system),
        _ => {
            if system.unimplemented_svcs.insert(number) {
                log::warn!(
                    "unimplemented svc 0x{number:02X} at 0x{:08X} (r0={:08X} r1={:08X} r2={:08X} r3={:08X})",
                    system.cpu.current_pc(),
                    system.cpu.regs[0],
                    system.cpu.regs[1],
                    system.cpu.regs[2],
                    system.cpu.regs[3],
                );
            }
            system.cpu.regs[0] = errors::UNIMPLEMENTED.0;
        }
    }
}

fn control_memory(system: &mut System) {
    let operation = system.cpu.regs[0];
    let addr0 = system.cpu.regs[1];
    let addr1 = system.cpu.regs[2];
    let size = system.cpu.regs[3];
    let permission = system.cpu.regs[4];

    let op = operation & MEMOP_OP_MASK;
    let linear = operation & MEMOP_LINEAR_FLAG != 0;

    if size & PAGE_MASK != 0 {
        log::warn!("svcControlMemory with unaligned size 0x{size:X}");
        system.cpu.regs[0] = errors::MISALIGNED_SIZE.0;
        return;
    }

    let perm = Permission::from_bits_truncate(permission & 0x7);

    match op {
        MEMOP_ALLOC if linear => {
            let region = system.kernel.memory_region;
            let Some(block) = system.memory.phys.allocate(region, size) else {
                log::error!("out of linear memory allocating 0x{size:X}");
                system.cpu.regs[0] = errors::OUT_OF_MEMORY.0;
                return;
            };
            // guests derive physical addresses from virtual ones: this offset must match exactly
            let vaddr = system.kernel.linear_base + (block.addr - FCRAM_PADDR);
            system.memory.zero_physical(block.addr, block.size);
            system.memory.map(
                vaddr,
                block.addr,
                block.size,
                perm | Permission::READ,
                MemoryState::Continuous,
            );
            system.kernel.linear_top = system.kernel.linear_top.max(vaddr + block.size);
            log::debug!(
                "linear alloc 0x{size:X} -> va 0x{vaddr:08X} pa 0x{:08X}",
                block.addr
            );
            system.cpu.regs[0] = 0;
            system.cpu.regs[1] = vaddr;
        }
        MEMOP_ALLOC => {
            let base = if addr0 == 0 {
                system.kernel.heap_top
            } else {
                addr0
            };
            let region = system.kernel.memory_region;
            let Some(block) = system.memory.phys.allocate(region, size) else {
                log::error!("out of heap memory allocating 0x{size:X}");
                system.cpu.regs[0] = errors::OUT_OF_MEMORY.0;
                return;
            };
            system.memory.zero_physical(block.addr, block.size);
            system.memory.map(
                base,
                block.addr,
                block.size,
                perm | Permission::READ,
                MemoryState::Private,
            );
            system.kernel.heap_top = system.kernel.heap_top.max(base + block.size);
            log::debug!("heap alloc 0x{size:X} at 0x{base:08X}");
            system.cpu.regs[0] = 0;
            system.cpu.regs[1] = base;
        }
        MEMOP_FREE => {
            if let Some(mapping) = system.memory.mapping_at(addr0).copied() {
                let offset = addr0 - mapping.base;
                system.memory.phys.free(crate::memory::PhysicalBlock {
                    addr: mapping.paddr + offset,
                    size: size.min(mapping.size - offset),
                });
            }
            system.memory.unmap(addr0, size);
            system.cpu.regs[0] = 0;
            system.cpu.regs[1] = addr0;
        }
        MEMOP_MAP => {
            if let Some(mapping) = system.memory.mapping_at(addr1).copied() {
                let offset = addr1 - mapping.base;
                system.memory.map(
                    addr0,
                    mapping.paddr + offset,
                    size,
                    perm | Permission::RW,
                    MemoryState::Aliased,
                );
                system.cpu.regs[0] = 0;
            } else {
                log::warn!("svcControlMemory MAP of unmapped source 0x{addr1:08X}");
                system.cpu.regs[0] = errors::INVALID_ADDRESS.0;
            }
            system.cpu.regs[1] = addr0;
        }
        MEMOP_UNMAP => {
            system.memory.unmap(addr0, size);
            system.cpu.regs[0] = 0;
            system.cpu.regs[1] = addr0;
        }
        MEMOP_PROTECT | MEMOP_RESERVE => {
            system.cpu.regs[0] = 0;
            system.cpu.regs[1] = addr0;
        }
        _ => {
            log::warn!("svcControlMemory with unknown operation 0x{operation:X}");
            system.cpu.regs[0] = errors::INVALID_ENUM_VALUE.0;
        }
    }
}

fn query_memory(system: &mut System) {
    let addr = system.cpu.regs[2];
    let info = system.memory.query(addr);
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = info.base;
    system.cpu.regs[2] = info.size;
    system.cpu.regs[3] = info.permission;
    system.cpu.regs[4] = info.state;
    system.cpu.regs[5] = 0;
}

fn create_memory_block(system: &mut System) {
    let addr = system.cpu.regs[1];
    let size = system.cpu.regs[2];

    let paddr = if addr == 0 {
        match system
            .memory
            .phys
            .allocate(crate::memory::MemoryRegion::Base, size)
        {
            Some(block) => block.addr,
            None => {
                system.cpu.regs[0] = errors::OUT_OF_MEMORY.0;
                return;
            }
        }
    } else {
        match system.memory.mapping_at(addr) {
            Some(mapping) => mapping.paddr + (addr - mapping.base),
            None => {
                system.cpu.regs[0] = errors::INVALID_ADDRESS.0;
                return;
            }
        }
    };

    let object = system
        .kernel
        .objects
        .insert(KObject::SharedMemory(super::object::SharedMemory {
            name: format!("MemoryBlock@{addr:08X}"),
            address: addr,
            size,
            paddr,
            mapped_at: None,
        }));
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, "MemoryBlock");
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn map_memory_block(system: &mut System) {
    let handle = system.cpu.regs[0];
    let addr = system.cpu.regs[1];
    let permission = system.cpu.regs[2];

    let Some(object) = system.kernel.resolve(handle) else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcMapMemoryBlock");
        return;
    };
    let Some(KObject::SharedMemory(block)) = system.kernel.objects.get(object) else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcMapMemoryBlock");
        return;
    };

    let (paddr, size) = (block.paddr, block.size);
    let font = system.services.apt.shared_font.filter(|_| block.name == "SharedFont").map(|(at, _)| at);
    let addr = if addr == 0 && font.is_some() {
        font.unwrap_or_default()
    } else if addr == 0 {
        let pages = size.div_ceil(PAGE_SIZE);
        let free = |at: u32| (0..pages).all(|page| system.memory.mapping_at(at + page * PAGE_SIZE).is_none());
        let mut candidate = SHARED_MEMORY_VADDR;
        while !free(candidate) {
            candidate += PAGE_SIZE;
        }
        candidate
    } else {
        addr
    };

    let perm = Permission::from_bits_truncate(permission & 0x7) | Permission::READ;
    system
        .memory
        .map(addr, paddr, size, perm, MemoryState::Shared);

    let name = if let Some(KObject::SharedMemory(block)) = system.kernel.objects.get_mut(object) {
        block.mapped_at = Some(addr);
        block.name.clone()
    } else {
        String::new()
    };

    match name.as_str() {
        "GSP" => system.services.gsp.shared_memory_address = addr,
        "HID" => {
            system.services.hid.shared_memory_address = addr;
            system.services.hid.shared_memory_paddr = paddr;
        }
        "SharedFont" => crate::services::shared_font::relocate(&mut system.memory, addr, paddr),
        _ => {}
    }

    log::debug!("mapped {name} block handle 0x{handle:X} at 0x{addr:08X} (0x{size:X} bytes)");
    system.cpu.regs[0] = 0;
}

fn unmap_memory_block(system: &mut System) {
    let handle = system.cpu.regs[0];
    let addr = system.cpu.regs[1];
    if let Some(object) = system.kernel.resolve(handle) {
        if let Some(KObject::SharedMemory(block)) = system.kernel.objects.get(object) {
            let size = block.size;
            if block.name == "GSP" && system.services.gsp.shared_memory_address == addr {
                system.services.gsp.shared_memory_address = 0;
            }
            system.memory.unmap(addr, size);
        }
    }
    system.cpu.regs[0] = 0;
}

fn create_thread(system: &mut System) {
    let priority = system.cpu.regs[0];
    let entry = system.cpu.regs[1];
    let arg = system.cpu.regs[2];
    let stack_top = system.cpu.regs[3];
    let processor_id = system.cpu.regs[4] as i32;

    let id = system.kernel.create_thread(
        format!("thread{}", system.kernel.threads.len()),
        entry,
        stack_top,
        arg,
        priority,
        processor_id,
    );
    system.map_tls_page(id);
    let tls = system.kernel.thread(id).tls;
    system.memory.write_bytes(tls, &[0; zakuro_common::memory_map::TLS_ENTRY_SIZE as usize]);

    let handle = system.kernel.thread_handle(id);
    log::debug!(
        "svcCreateThread: thread{id} handle 0x{handle:X} priority {priority} core {processor_id} entry 0x{entry:08X} arg 0x{arg:08X} stack 0x{stack_top:08X}"
    );
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn exit_thread(system: &mut System) {
    if let Some(id) = system.kernel.current_thread {
        log::debug!("thread {} exited", system.kernel.thread(id).name);
        system.kernel.end_thread(id);
    }
}

fn exit_process(system: &mut System) {
    log::info!("guest called svcExitProcess");
    for thread in system.kernel.threads.iter_mut() {
        thread.status = ThreadStatus::Dead;
    }
    system.kernel.current_thread = None;
    system.kernel.reschedule_pending = true;
    system.exited = true;
}

const YIELD_TICKS: u64 = 20_000;

fn sleep_thread(system: &mut System) {
    let nanos = (system.cpu.regs[0] as u64) | ((system.cpu.regs[1] as u64) << 32);
    let tick = system.cpu.cycles;
    if (nanos as i64) < 0 {
        system.cpu.regs[0] = 0;
        return;
    }
    let ticks = if nanos != 0 {
        nanos_to_ticks(nanos)
    } else if system.kernel.others_ready() {
        YIELD_TICKS
    } else {
        0
    };
    system.kernel.sleep_current(ticks, tick);
    system.cpu.regs[0] = 0;
}

fn get_thread_priority(system: &mut System) {
    let handle = system.cpu.regs[1];
    match resolve_thread(system, handle) {
        Some(id) => {
            system.cpu.regs[0] = 0;
            system.cpu.regs[1] = system.kernel.thread(id).priority;
        }
        None => system.cpu.regs[0] = invalid_handle(system, handle, "svcGetThreadPriority"),
    }
}

fn set_thread_priority(system: &mut System) {
    let handle = system.cpu.regs[0];
    let priority = system.cpu.regs[1];
    match resolve_thread(system, handle) {
        Some(id) => {
            let thread = system.kernel.thread_mut(id);
            thread.base_priority = priority.min(super::LOWEST_PRIORITY);
            thread.priority = thread.base_priority;
            system.kernel.reschedule_pending = true;
            system.kernel.priorities_stale = true;
            system.cpu.regs[0] = 0;
        }
        None => system.cpu.regs[0] = invalid_handle(system, handle, "svcSetThreadPriority"),
    }
}

fn get_thread_id(system: &mut System) {
    let handle = system.cpu.regs[1];
    match resolve_thread(system, handle) {
        Some(id) => {
            system.cpu.regs[0] = 0;
            system.cpu.regs[1] = system.kernel.thread(id).guest_id;
        }
        None => system.cpu.regs[0] = invalid_handle(system, handle, "svcGetThreadId"),
    }
}

fn resolve_thread(system: &mut System, handle: u32) -> Option<super::thread::ThreadId> {
    if handle == CURRENT_THREAD {
        return system.kernel.current_thread;
    }
    match system.kernel.objects.get(system.kernel.handles.resolve(handle)?) {
        Some(KObject::Thread(id)) => Some(*id),
        _ => None,
    }
}

fn create_mutex(system: &mut System) {
    let initially_locked = system.cpu.regs[1] != 0;
    let mut mutex = sync::Mutex::new("Mutex");
    if initially_locked {
        mutex.owner = system.kernel.current_thread;
        mutex.lock_count = 1;
    }
    let object = system.kernel.objects.insert(KObject::Mutex(mutex));
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, "Mutex");
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn release_mutex(system: &mut System) {
    let handle = system.cpu.regs[0];
    let Some(object) = system.kernel.resolve(handle) else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcReleaseMutex");
        return;
    };
    let current = system.kernel.current_thread;
    if let Some(KObject::Mutex(mutex)) = system.kernel.objects.get_mut(object) {
        if mutex.owner.is_none() || mutex.owner != current {
            system.cpu.regs[0] = NOT_MUTEX_OWNER;
            return;
        }
        mutex.lock_count = mutex.lock_count.saturating_sub(1);
        if mutex.lock_count == 0 {
            mutex.owner = None;
            if system.kernel.waited_on(object, current) {
                system.kernel.reschedule_pending = true;
                system.kernel.priorities_stale = true;
            }
        }
        system.cpu.regs[0] = 0;
    } else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcReleaseMutex");
    }
}

fn create_semaphore(system: &mut System) {
    let initial = system.cpu.regs[1] as i32;
    let max = system.cpu.regs[2] as i32;
    let object = system
        .kernel
        .objects
        .insert(KObject::Semaphore(sync::Semaphore {
            name: "Semaphore".into(),
            count: initial,
            max_count: max,
        }));
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, "Semaphore");
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn release_semaphore(system: &mut System) {
    let handle = system.cpu.regs[1];
    let count = system.cpu.regs[2] as i32;
    let Some(object) = system.kernel.resolve(handle) else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcReleaseSemaphore");
        return;
    };
    if let Some(KObject::Semaphore(semaphore)) = system.kernel.objects.get_mut(object) {
        let previous = semaphore.count;
        semaphore.count = (semaphore.count + count).min(semaphore.max_count);
        system.kernel.reschedule_pending = true;
        system.cpu.regs[0] = 0;
        system.cpu.regs[1] = previous as u32;
    } else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcReleaseSemaphore");
    }
}

fn create_event(system: &mut System) {
    let reset_type = ResetType::from_raw(system.cpu.regs[1]);
    let (_, handle) = system.kernel.create_event(reset_type, "Event");
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn signal_event(system: &mut System) {
    let handle = system.cpu.regs[0];
    match system.kernel.resolve(handle) {
        Some(object) => {
            system.kernel.signal_event(object);
            system.cpu.regs[0] = 0;
        }
        None => system.cpu.regs[0] = invalid_handle(system, handle, "svcSignalEvent"),
    }
}

fn clear_event(system: &mut System) {
    let handle = system.cpu.regs[0];
    match system.kernel.resolve(handle) {
        Some(object) => {
            system.kernel.clear_event(object);
            system.cpu.regs[0] = 0;
        }
        None => system.cpu.regs[0] = invalid_handle(system, handle, "svcClearEvent"),
    }
}

fn create_timer(system: &mut System) {
    let reset_type = ResetType::from_raw(system.cpu.regs[1]);
    let object = system.kernel.objects.insert(KObject::Timer(sync::Timer {
        name: "Timer".into(),
        reset_type,
        signaled: false,
        fire_at: None,
        interval: 0,
    }));
    if !system.kernel.timers.contains(&object) {
        system.kernel.timers.push(object);
    }
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, "Timer");
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn set_timer(system: &mut System) {
    let handle = system.cpu.regs[0];
    let nanos = |low: u32, high: u32| ((low as u64) | ((high as u64) << 32)) as i64;
    let initial = nanos(system.cpu.regs[2], system.cpu.regs[3]).max(0) as u64;
    let interval = nanos(system.cpu.regs[1], system.cpu.regs[4]).max(0) as u64;
    let now = system.cpu.cycles;
    system.kernel.catch_up_timers(now);

    let Some(object) = system.kernel.resolve(handle) else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcSetTimer");
        return;
    };
    if let Some(KObject::Timer(timer)) = system.kernel.objects.get_mut(object) {
        timer.fire_at = Some(now.saturating_add(nanos_to_ticks(initial)));
        system.kernel.timer_changes += 1;
        timer.interval = nanos_to_ticks(interval);
        timer.signaled = false;
        system.cpu.regs[0] = 0;
    } else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcSetTimer");
    }
}

fn cancel_timer(system: &mut System) {
    let handle = system.cpu.regs[0];
    system.kernel.catch_up_timers(system.cpu.cycles);
    if let Some(object) = system.kernel.resolve(handle) {
        if let Some(KObject::Timer(timer)) = system.kernel.objects.get_mut(object) {
            timer.fire_at = None;
            system.kernel.timer_changes += 1;
        }
    }
    system.cpu.regs[0] = 0;
}

fn clear_timer(system: &mut System) {
    let handle = system.cpu.regs[0];
    system.kernel.catch_up_timers(system.cpu.cycles);
    if let Some(object) = system.kernel.resolve(handle) {
        if let Some(KObject::Timer(timer)) = system.kernel.objects.get_mut(object) {
            timer.signaled = false;
        }
    }
    system.cpu.regs[0] = 0;
}

fn create_address_arbiter(system: &mut System) {
    let object = system
        .kernel
        .objects
        .insert(KObject::AddressArbiter(sync::AddressArbiter::default()));
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, "AddressArbiter");
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn arbitrate_address(system: &mut System) {
    let handle = system.cpu.regs[0];
    let address = system.cpu.regs[1];
    let Some(kind) = ArbitrationType::from_raw(system.cpu.regs[2]) else {
        system.cpu.regs[0] = errors::INVALID_ENUM_VALUE.0;
        return;
    };
    let value = system.cpu.regs[3] as i32;
    let timeout_nanos = ((system.cpu.regs[4] as u64) | ((system.cpu.regs[5] as u64) << 32)) as i64;

    let Some(object) = system.kernel.resolve(handle) else {
        system.cpu.regs[0] = invalid_handle(system, handle, "svcArbitrateAddress");
        return;
    };

    system.cpu.regs[0] = 0;

    log::trace!(
        "svcArbitrateAddress({kind:?}) on 0x{address:08X} value {value} (memory holds {})",
        system.memory.read32(address) as i32
    );

    if kind == ArbitrationType::Signal {
        let count = if value < 0 { usize::MAX } else { value as usize };
        let mut to_wake = Vec::new();
        let kernel = &mut system.kernel;
        let threads = &kernel.threads;
        if let Some(KObject::AddressArbiter(arbiter)) = kernel.objects.get_mut(object) {
            arbiter.waiters.retain(|&(thread, addr)| {
                let parked = &threads[thread as usize];
                parked.status == ThreadStatus::WaitArbiter && parked.wait_address == Some(addr)
            });
            while to_wake.len() < count {
                let parked = arbiter.waiters.iter().enumerate().filter(|(_, &(_, addr))| addr == address);
                let Some((next, _)) = parked.min_by_key(|(_, &(thread, _))| threads[thread as usize].priority) else {
                    break;
                };
                to_wake.push(arbiter.waiters.remove(next).0);
            }
        }
        if to_wake.is_empty() && system.kernel.current().is_some_and(|thread| thread.priority >= 50) {
            system.cpu.cycles += IDLE_SIGNAL_COST;
        }
        for thread in to_wake {
            let thread = system.kernel.thread_mut(thread);
            thread.clear_wait();
            thread.wait_result = Some(WaitResult::Signaled(0));
            thread.status = ThreadStatus::Ready;
        }
        system.kernel.reschedule_pending = true;
        return;
    }

    let current = system.memory.read32(address) as i32;
    if current >= value {
        return;
    }
    if kind.decrements() {
        system.memory.write32(address, (current - 1) as u32);
    }

    let Some(thread_id) = system.kernel.current_thread else {
        return;
    };
    if let Some(KObject::AddressArbiter(arbiter)) = system.kernel.objects.get_mut(object) {
        arbiter.waiters.retain(|&(thread, _)| thread != thread_id);
        arbiter.waiters.push((thread_id, address));
    }
    let now = system.cpu.cycles;
    let thread = system.kernel.thread_mut(thread_id);
    thread.clear_wait();
    thread.wait_address = Some(address);
    thread.wakeup_at = if kind.has_timeout() && timeout_nanos >= 0 {
        Some(now.saturating_add(nanos_to_ticks(timeout_nanos as u64)))
    } else {
        None
    };
    thread.status = ThreadStatus::WaitArbiter;
    thread.wait_syscall = Some(WaitSyscall::ArbitrateAddress);
    if let Some(at) = thread.wakeup_at {
        system.kernel.timeout_at(at);
    }
    system.kernel.reschedule_pending = true;
}

fn wait_synchronization1(system: &mut System) {
    let handle = system.cpu.regs[0];
    system.kernel.catch_up_timers(system.cpu.cycles);
    let timeout = (system.cpu.regs[2] as u64) | ((system.cpu.regs[3] as u64) << 32);
    let signed_timeout = timeout as i64;

    let Some(object) = system.kernel.resolve(handle) else {
        log::warn!("svcWaitSynchronization1 on invalid handle 0x{handle:X}");
        system.cpu.regs[0] = errors::INVALID_HANDLE.0;
        return;
    };

    let Some(thread_id) = system.kernel.current_thread else {
        system.cpu.regs[0] = 0;
        return;
    };

    if system.kernel.is_signaled(object, thread_id) {
        system.kernel.acquire_public(object, thread_id);
        system.cpu.regs[0] = 0;
        return;
    }

    if signed_timeout == 0 {
        system.cpu.regs[0] = errors::TIMEOUT.0;
        return;
    }

    let tick = system.cpu.cycles;
    let ticks = (signed_timeout > 0).then(|| nanos_to_ticks(timeout));
    system.kernel.begin_wait(vec![object], false, ticks, tick);
    system.kernel.thread_mut(thread_id).wait_syscall = Some(WaitSyscall::WaitSynchronization1);
}

fn wait_synchronization_n(system: &mut System) {
    system.kernel.catch_up_timers(system.cpu.cycles);
    let handles_ptr = system.cpu.regs[1];
    let count = system.cpu.regs[2];
    let wait_all = system.cpu.regs[3] != 0;
    let timeout = (system.cpu.regs[0] as u64) | ((system.cpu.regs[4] as u64) << 32);
    let signed_timeout = timeout as i64;

    let mut objects = Vec::with_capacity(count as usize);
    for i in 0..count {
        let handle = system.memory.read32(handles_ptr + i * 4);
        match system.kernel.resolve(handle) {
            Some(object) => objects.push(object),
            None => {
                log::warn!("svcWaitSynchronizationN: invalid handle 0x{handle:X} at index {i}");
                system.cpu.regs[0] = errors::INVALID_HANDLE.0;
                return;
            }
        }
    }

    let Some(thread_id) = system.kernel.current_thread else {
        system.cpu.regs[0] = 0;
        return;
    };

    let signaled = |object: &ObjectId| system.kernel.is_signaled(*object, thread_id);
    let satisfied = if wait_all { objects.iter().all(signaled).then_some(0) } else { objects.iter().position(signaled) };

    if let Some(index) = satisfied {
        if wait_all {
            for &object in &objects {
                system.kernel.acquire_public(object, thread_id);
            }
        } else {
            system.kernel.acquire_public(objects[index], thread_id);
        }
        system.cpu.regs[0] = 0;
        system.cpu.regs[1] = index as u32;
        return;
    }

    if signed_timeout == 0 {
        system.cpu.regs[0] = errors::TIMEOUT.0;
        return;
    }

    let tick = system.cpu.cycles;
    let ticks = (signed_timeout > 0).then(|| nanos_to_ticks(timeout));
    system.kernel.begin_wait(objects, wait_all, ticks, tick);
    system.kernel.thread_mut(thread_id).wait_syscall = Some(WaitSyscall::WaitSynchronizationN);
}

fn close_handle(system: &mut System) {
    let handle = system.cpu.regs[0];
    system
        .kernel
        .handles
        .close(&mut system.kernel.objects, handle);
    system.cpu.regs[0] = 0;
}

fn duplicate_handle(system: &mut System) {
    let handle = system.cpu.regs[1];
    match system.kernel.resolve(handle) {
        Some(object) => {
            let label = system.kernel.handles.label(handle).to_owned();
            let new_handle = system.kernel.handles.duplicate_object(
                &mut system.kernel.objects,
                object,
                &label,
            );
            system.cpu.regs[0] = 0;
            system.cpu.regs[1] = new_handle;
        }
        None => {
            log::warn!("svcDuplicateHandle on invalid handle 0x{handle:X}");
            system.cpu.regs[0] = errors::INVALID_HANDLE.0;
        }
    }
}

fn connect_to_port(system: &mut System) {
    let name_ptr = system.cpu.regs[1];
    let name = system.memory.read_cstring(name_ptr, 12);
    log::debug!("svcConnectToPort(\"{name}\")");

    let object = system
        .kernel
        .objects
        .insert(KObject::ClientPort(name.clone()));
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, &name);
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn send_sync_request(system: &mut System) {
    let handle = system.cpu.regs[0];
    let Some(object) = system.kernel.resolve(handle) else {
        log::warn!("svcSendSyncRequest on invalid handle 0x{handle:X}");
        system.cpu.regs[0] = errors::INVALID_HANDLE.0;
        return;
    };

    let target = match system.kernel.objects.get(object) {
        Some(KObject::ClientPort(name)) => crate::services::Target::port(name.clone()),
        Some(KObject::ClientSession(session)) => {
            crate::services::Target::service(session.service.clone(), session.subhandle)
        }
        _ => {
            log::warn!("svcSendSyncRequest on a {} handle", {
                system
                    .kernel
                    .objects
                    .get(object)
                    .map_or("missing", |o| o.type_name())
            });
            system.cpu.regs[0] = errors::INVALID_HANDLE.0;
            return;
        }
    };

    system.cpu.regs[0] = 0;
    crate::services::handle_request(system, target);
    if system.kernel.current().is_some_and(|thread| thread.status == ThreadStatus::Running) && system.kernel.others_ready() {
        let tick = system.cpu.cycles;
        system.kernel.sleep_current(REQUEST_TICKS, tick);
    }
}

pub(crate) const REQUEST_TICKS: u64 = nanos_to_ticks(39_000);

fn get_system_tick(system: &mut System) {
    let tick = system.cpu.cycles.max(system.kernel.clock_floor);
    system.cpu.regs[0] = tick as u32;
    system.cpu.regs[1] = (tick >> 32) as u32;
    let now = system.cpu.cycles;
    system.cpu.cycles += tick_cost(&mut system.kernel.spins[crate::dual::core() as usize], now);
}

pub(crate) const SYSTEM_TICK_COST: u64 = 150;

const SPIN_GAP: u64 = 4096;
const SPINNING: u32 = 32;
const SPIN_COST: u64 = 2048;

pub(crate) fn tick_cost(spin: &mut (u64, u32), now: u64) -> u64 {
    *spin = (now, if now.saturating_sub(spin.0) < SPIN_GAP { spin.1.saturating_add(1) } else { 0 });
    if spin.1 >= SPINNING { SPIN_COST } else { SYSTEM_TICK_COST }
}

const IDLE_SIGNAL_COST: u64 = 1614;

const NOT_MUTEX_OWNER: u32 = 0xD8E0_041F;

fn get_system_info(system: &mut System) {
    let kind = system.cpu.regs[1];
    let param = system.cpu.regs[2];
    let value: u64 = match (kind, param) {
        (0, 0) => system
            .memory
            .phys
            .region_used(crate::memory::MemoryRegion::Application) as u64,
        (0, 1) => system
            .memory
            .phys
            .region_used(crate::memory::MemoryRegion::System) as u64,
        (0, 2) => system
            .memory
            .phys
            .region_used(crate::memory::MemoryRegion::Base) as u64,
        (2, 0) => system.kernel.live_thread_count() as u64,
        (26, _) => 0,
        _ => {
            log::debug!("svcGetSystemInfo({kind}, {param}) is not implemented");
            0
        }
    };
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = value as u32;
    system.cpu.regs[2] = (value >> 32) as u32;
}

fn get_handle_info(system: &mut System) {
    let (handle, kind) = (system.cpu.regs[1], system.cpu.regs[2]);
    let Some(object) = system.kernel.resolve(handle) else {
        system.cpu.regs[0] = errors::INVALID_HANDLE.0;
        return;
    };
    let value = match kind {
        0 | 2 | 0x32107 => 0,
        1 => system.kernel.objects.holders(object).saturating_sub(1),
        _ => {
            system.cpu.regs[0] = errors::INVALID_ENUM_VALUE.0;
            return;
        }
    };
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = value;
    system.cpu.regs[2] = 0;
}

fn get_process_info(system: &mut System) {
    let kind = system.cpu.regs[2];
    let value: u64 = match kind {
        2 => system
            .memory
            .phys
            .region_used(system.kernel.memory_region) as u64,
        20 => 0x2000_0000u32.wrapping_sub(system.kernel.linear_base) as u64,
        _ => 0,
    };
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = value as u32;
    system.cpu.regs[2] = (value >> 32) as u32;
}

fn open_process(system: &mut System) {
    if system.cpu.regs[1] != system.kernel.process_id {
        system.cpu.regs[0] = errors::INVALID_HANDLE.0;
        return;
    }
    let object = system.kernel.objects.insert(KObject::Process);
    let handle = system.kernel.handles.create(&mut system.kernel.objects, object, "Process");
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

fn control_process_memory(system: &mut System) {
    let [_, addr, _, size, operation, permission] = std::array::from_fn(|index| system.cpu.regs[index]);
    let permission = Permission::from_bits_truncate(permission & 0x7);
    system.cpu.regs[0] = if operation & MEMOP_OP_MASK != MEMOP_PROTECT {
        log::warn!("svcControlProcessMemory operation {operation} at 0x{addr:08X} isn't there");
        errors::UNIMPLEMENTED.0
    } else if (addr | size) & PAGE_MASK != 0 {
        errors::MISALIGNED_SIZE.0
    } else if system.memory.protect(addr, size, permission) {
        log::info!("the code changes what 0x{size:X} bytes of memory at 0x{addr:08X} may be used for, {permission:?}");
        0
    } else {
        errors::INVALID_ADDRESS.0
    };
}

fn get_process_id(system: &mut System) {
    let handle = system.cpu.regs[1];
    let _ = handle;
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = system.kernel.process_id;
}

fn get_resource_limit(system: &mut System) {
    let _process = system.cpu.regs[1];
    let object = system.kernel.objects.insert(KObject::ResourceLimit);
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, "ResourceLimit");
    system.cpu.regs[0] = 0;
    system.cpu.regs[1] = handle;
}

const RESOURCE_PRIORITY: u32 = 0;
const RESOURCE_COMMIT: u32 = 1;
const RESOURCE_THREAD: u32 = 2;
const RESOURCE_EVENT: u32 = 3;
const RESOURCE_MUTEX: u32 = 4;
const RESOURCE_SEMAPHORE: u32 = 5;
const RESOURCE_TIMER: u32 = 6;
const RESOURCE_SHARED_MEMORY: u32 = 7;
const RESOURCE_ADDRESS_ARBITER: u32 = 8;
const RESOURCE_CPU_TIME: u32 = 9;

fn resource_limit_values(system: &mut System, current: bool) {
    let values_ptr = system.cpu.regs[0];
    let names_ptr = system.cpu.regs[2];
    let count = system.cpu.regs[3];

    for i in 0..count {
        let name = system.memory.read32(names_ptr + i * 4);
        let value: i64 = match (name, current) {
            (RESOURCE_COMMIT, false) => {
                system.memory.phys.region_size(system.kernel.memory_region) as i64
            }
            (RESOURCE_COMMIT, true) => {
                system.memory.phys.region_used(system.kernel.memory_region) as i64
            }
            (RESOURCE_PRIORITY, _) => 0x18,
            (RESOURCE_THREAD, false) => 128,
            (RESOURCE_THREAD, true) => system.kernel.live_thread_count() as i64,
            (RESOURCE_EVENT, false) => 128,
            (RESOURCE_MUTEX, false) => 64,
            (RESOURCE_SEMAPHORE, false) => 32,
            (RESOURCE_TIMER, false) => 16,
            (RESOURCE_SHARED_MEMORY, false) => 32,
            (RESOURCE_ADDRESS_ARBITER, false) => 8,
            (RESOURCE_CPU_TIME, _) => 0,
            _ => 0,
        };
        system
            .memory
            .write32(values_ptr + i * 8, value as u32);
        system
            .memory
            .write32(values_ptr + i * 8 + 4, (value >> 32) as u32);
    }
    system.cpu.regs[0] = 0;
}

fn get_resource_limit_limit_values(system: &mut System) {
    resource_limit_values(system, false);
}

fn get_resource_limit_current_values(system: &mut System) {
    resource_limit_values(system, true);
}

fn svc_break(system: &mut System) {
    let reason = system.cpu.regs[0];
    let kind = match reason {
        0 => "panic",
        1 => "assert",
        2 => "user",
        _ => "unknown",
    };
    log::error!(
        "guest called svcBreak ({kind}) at 0x{:08X}",
        system.cpu.current_pc()
    );
    log::error!("{:?}", system.cpu);
    log::error!("the instructions leading here were:");
    let recent = system.recent_instructions();
    for &entry in recent.iter().rev().take(24).rev() {
        log::error!(
            "  0x{:08X} {}",
            entry & !1,
            if entry & 1 != 0 { "T" } else { "A" }
        );
    }
    system.broke = true;
}

fn output_debug_string(system: &mut System) {
    let ptr = system.cpu.regs[0];
    let len = system.cpu.regs[1].min(0x1000) as usize;
    let mut buf = vec![0u8; len];
    system.memory.read_bytes(ptr, &mut buf);
    let text = String::from_utf8_lossy(&buf);
    log::info!("[guest] {}", text.trim_end());
    system.debug_output.push_str(text.trim_end());
    system.debug_output.push('\n');
    system.cpu.regs[0] = 0;
}

impl super::Kernel {
    pub fn acquire_public(&mut self, object: ObjectId, waiter: super::thread::ThreadId) {
        self.acquire(object, waiter)
    }
}

pub const THREAD_EXIT_ADDRESS: VAddr = THREAD_EXIT_MAGIC;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_the_clock_takes_time() {
        let mut system = System::new(crate::Config::default());
        let mut read = || {
            dispatch(&mut system, 0x28);
            system.cpu.regs[0] as u64 | (system.cpu.regs[1] as u64) << 32
        };
        let first = read();
        assert_eq!(read() - first, SYSTEM_TICK_COST);
    }

    #[test]
    fn handle_info_of_the_process() {
        let mut system = System::new(crate::Config::default());
        let mut ask = |kind: u32| {
            system.cpu.regs[1..3].copy_from_slice(&[0xFFFF_8001, kind]);
            dispatch(&mut system, 0x29);
            (system.cpu.regs[0], system.cpu.regs[1])
        };
        assert_eq!(ask(0), (0, 0));
        assert_eq!(ask(3).0, errors::INVALID_ENUM_VALUE.0);
    }

    #[test]
    fn the_second_core_never_reads_the_clock_behind_the_first() {
        let mut system = System::new(crate::Config::default());
        system.cpu.cycles = 1000;
        system.kernel.clock_floor = 5000;
        dispatch(&mut system, 0x28);
        assert_eq!(system.cpu.regs[0] as u64 | (system.cpu.regs[1] as u64) << 32, 5000);
    }

    #[test]
    fn freed_memory_comes_back_zeroed() {
        let mut system = System::new(crate::Config::default());
        let control = |system: &mut System, operation: u32, address: u32, size: u32| {
            system.cpu.regs[..5].copy_from_slice(&[operation, address, 0, size, 3]);
            dispatch(system, 0x01);
            (system.cpu.regs[0], system.cpu.regs[1])
        };
        let (result, address) = control(&mut system, MEMOP_ALLOC | MEMOP_LINEAR_FLAG, 0, 0x2000);
        assert_eq!(result, 0);
        system.memory.write32(address + 0x1000, 0xDEAD_BEEF);
        let paddr = system.memory.mapping_at(address).map(|m| m.paddr).unwrap();
        control(&mut system, MEMOP_FREE, address + 0x1000, 0x1000);
        let (_, again) = control(&mut system, MEMOP_ALLOC | MEMOP_LINEAR_FLAG, 0, 0x1000);
        assert_eq!(system.memory.mapping_at(again).map(|m| m.paddr), Some(paddr + 0x1000), "the freed half");
        assert_eq!(system.memory.read32(again), 0);
    }
}
