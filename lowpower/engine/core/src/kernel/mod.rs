pub mod ipc;
pub mod object;
pub mod svc;
pub mod sync;
pub mod thread;

use serde::{Deserialize, Serialize};
use zakuro_common::memory_map::{TLS_AREA_VADDR, TLS_ENTRY_SIZE};
use zakuro_common::VAddr;
use zakuro_cpu::Cpu;

use crate::memory::MemoryRegion;
use object::{Handle, HandleTable, KObject, ObjectId, ObjectStore, CURRENT_PROCESS, CURRENT_THREAD};
use sync::ResetType;
use thread::{Thread, ThreadId, ThreadStatus, WaitResult};

pub const LOWEST_PRIORITY: u32 = 0x3F;

const STARVATION_TICKS: u64 = 4 * crate::CYCLES_PER_FRAME;
const SPIN_SAMPLES: u32 = 4;
const SPIN_SHARE: u32 = 8;

#[derive(Default, Serialize, Deserialize)]
pub struct Threads {
    list: Vec<Thread>,
    changes: u64,
}

impl std::ops::Deref for Threads {
    type Target = Vec<Thread>;
    fn deref(&self) -> &Vec<Thread> {
        &self.list
    }
}

impl std::ops::DerefMut for Threads {
    fn deref_mut(&mut self) -> &mut Vec<Thread> {
        self.changes += 1;
        &mut self.list
    }
}

impl std::fmt::Debug for Threads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.list.fmt(f)
    }
}

type Outlook = (Option<u64>, bool, bool, bool);
type OutlookFrom = (u64, Option<ThreadId>, u8, bool, usize, bool, u64, usize);

#[derive(Serialize, Deserialize)]
pub struct Kernel {
    pub objects: ObjectStore,
    pub handles: HandleTable,
    pub threads: Threads,
    #[serde(skip)]
    outlook: std::cell::Cell<Option<(OutlookFrom, Outlook)>>,
    #[serde(skip)]
    core1: std::cell::Cell<Option<((u64, usize, bool), bool)>>,
    live: Vec<ThreadId>,
    pub current_thread: Option<ThreadId>,

    next_tls_slot: u32,
    free_tls: Vec<VAddr>,

    pub process_id: u32,
    pub program_id: u64,
    pub memory_region: MemoryRegion,

    pub heap_top: VAddr,
    pub linear_top: VAddr,
    pub linear_base: VAddr,

    pub reschedule_pending: bool,
    pub all_blocked: bool,
    relief: bool,
    spin_turns: u32,
    pub core: u8,
    pub two_cores: bool,
    pub clock_floor: u64,
    pub(crate) spins: [(u64, u32); 3],
    priorities_stale: bool,

    thread_objects: rustc_hash::FxHashMap<ThreadId, ObjectId>,
    process_object: Option<ObjectId>,
    created: u32,

    pub timers: Vec<ObjectId>,
    pub timer_changes: u64,
    pub pulsed: Vec<ObjectId>,
    swept: ((u64, u64), u64),
    waits: u64,
}

impl Kernel {
    pub fn new(program_id: u64, memory_region: MemoryRegion, linear_base: VAddr) -> Kernel {
        Kernel {
            objects: ObjectStore::default(),
            handles: HandleTable::default(),
            threads: Threads::default(),
            outlook: std::cell::Cell::new(None),
            core1: std::cell::Cell::new(None),
            live: Vec::new(),
            current_thread: None,
            next_tls_slot: 0,
            free_tls: Vec::new(),
            process_id: 0x22,
            program_id,
            memory_region,
            heap_top: zakuro_common::memory_map::HEAP_VADDR,
            linear_top: linear_base,
            linear_base,
            reschedule_pending: false,
            all_blocked: false,
            relief: false,
            spin_turns: 0,
            core: 0,
            two_cores: std::env::var_os("ZAKURO_ONE_CORE").is_none(),
            clock_floor: 0,
            spins: [(0, 0); 3],
            priorities_stale: false,
            thread_objects: Default::default(),
            process_object: None,
            created: 0,
            timers: Vec::new(),
            timer_changes: 0,
            pulsed: Vec::new(),
            swept: ((u64::MAX, u64::MAX), 0),
            waits: 0,
        }
    }

    pub fn allocate_tls(&mut self) -> VAddr {
        if let Some(addr) = self.free_tls.pop() {
            return addr;
        }
        let addr = TLS_AREA_VADDR + self.next_tls_slot * TLS_ENTRY_SIZE;
        self.next_tls_slot += 1;
        addr
    }

    pub fn create_thread(
        &mut self,
        name: impl Into<String>,
        entry: VAddr,
        stack_top: VAddr,
        arg: u32,
        priority: u32,
        processor_id: i32,
    ) -> ThreadId {
        let threads = &self.threads;
        let id = std::iter::from_fn(|| self.objects.ended_threads.pop())
            .find(|&id| threads[id as usize].status == ThreadStatus::Dead)
            .unwrap_or(threads.len() as ThreadId);
        let tls = self.allocate_tls();
        let mut thread = Thread::new(
            id,
            name,
            entry,
            stack_top,
            arg,
            priority.min(LOWEST_PRIORITY),
            tls,
            processor_id,
        );
        log::debug!(
            "created thread {id} '{}' entry=0x{entry:08X} sp=0x{stack_top:08X} prio={priority}",
            thread.name
        );
        thread.guest_id = self.created;
        self.created += 1;
        if id as usize == self.threads.len() {
            self.threads.push(thread);
        } else {
            self.threads[id as usize] = thread;
        }
        if !self.live.contains(&id) {
            self.live.push(id);
        }
        self.reschedule_pending = true;
        id
    }

    pub fn thread(&self, id: ThreadId) -> &Thread {
        &self.threads[id as usize]
    }

    pub fn thread_mut(&mut self, id: ThreadId) -> &mut Thread {
        &mut self.threads[id as usize]
    }

    pub fn current(&self) -> Option<&Thread> {
        self.current_thread.map(|id| self.thread(id))
    }

    pub fn current_mut(&mut self) -> Option<&mut Thread> {
        let id = self.current_thread?;
        Some(self.thread_mut(id))
    }

    pub fn thread_object(&mut self, id: ThreadId) -> ObjectId {
        if let Some(&object) = self.thread_objects.get(&id) {
            return object;
        }
        let object = self.objects.insert(KObject::Thread(id));
        self.objects.add_ref(object);
        self.thread_objects.insert(id, object);
        object
    }

    pub fn process_object(&mut self) -> ObjectId {
        if let Some(object) = self.process_object {
            return object;
        }
        let object = self.objects.insert(KObject::Process);
        self.objects.add_ref(object);
        self.process_object = Some(object);
        object
    }

    pub fn thread_handle(&mut self, id: ThreadId) -> Handle {
        let object = self.thread_object(id);
        self.handles.create(&mut self.objects, object, "Thread")
    }

    pub fn resolve(&mut self, handle: Handle) -> Option<ObjectId> {
        match handle {
            CURRENT_THREAD => {
                let id = self.current_thread?;
                Some(self.thread_object(id))
            }
            CURRENT_PROCESS => Some(self.process_object()),
            _ => self.handles.resolve(handle),
        }
    }

    pub fn schedule(&mut self, cpu: &mut Cpu, tick: u64) -> bool {
        self.fire_timers(tick);
        let moved = self.swept.0 != (self.objects.changes(), self.waits);
        if moved || tick >= self.swept.1 {
            let mut live = std::mem::take(&mut self.live);
            live.retain(|&id| self.threads[id as usize].status != ThreadStatus::Dead);
            let mut until = u64::MAX;
            for &id in &live {
                if !self.try_satisfy_wait(id, tick, moved) && self.threads[id as usize].status.is_blocked() {
                    until = until.min(self.threads[id as usize].wakeup_at.unwrap_or(u64::MAX));
                }
            }
            self.live = live;
            self.swept.1 = until;
        }
        if std::mem::take(&mut self.priorities_stale) {
            self.lend_priorities();
        }
        for id in std::mem::take(&mut self.pulsed) {
            match self.objects.get_mut(id) {
                Some(KObject::Event(event)) => event.signaled = false,
                Some(KObject::Timer(timer)) => timer.signaled = false,
                _ => {}
            }
        }

        if let Some(current) = self.current_thread {
            let thread = &mut self.threads[current as usize];
            if !thread.is_runnable() {
                thread.waited = true;
                thread.spin.1 = 0;
            } else {
                let mut seen = [0; 17];
                seen[..16].copy_from_slice(&cpu.regs);
                seen[16] = cpu.cpsr.to_bits();
                thread.spin = (seen, if thread.spin.0 == seen { thread.spin.1 + 1 } else { 0 });
            }
        }
        let mut next = self.pick_next();
        if let Some(chosen) = next.filter(|&id| self.threads[id as usize].spin.1 >= SPIN_SAMPLES) {
            self.spin_turns = self.spin_turns.wrapping_add(1);
            if !self.spin_turns.is_multiple_of(SPIN_SHARE) {
                next = self.pick_other(chosen, self.threads[chosen as usize].priority);
            }
        }
        self.all_blocked = next.is_none();
        if let Some(chosen) = next {
            let thread = &mut self.threads[chosen as usize];
            if thread.waited {
                thread.waited = false;
                thread.running_since = tick;
            }
            if tick.saturating_sub(thread.running_since) > STARVATION_TICKS {
                let priority = thread.priority;
                self.relief = !self.relief;
                if self.relief {
                    next = self.pick_other(chosen, priority).or(next);
                }
            }
        }
        if let Some(chosen) = next {
            let thread = &mut self.threads[chosen as usize];
            if thread.waited {
                thread.waited = false;
                thread.running_since = tick;
            }
        }

        let switched = match (self.current_thread, next) {
            (Some(current), Some(next)) if current == next => {
                self.threads[current as usize].status = ThreadStatus::Running;
                false
            }
            (current, Some(next)) => {
                if let Some(current) = current {
                    let thread = &mut self.threads[current as usize];
                    thread.context.save_from(cpu);
                    if thread.status == ThreadStatus::Running {
                        thread.status = ThreadStatus::Ready;
                    }
                }
                let thread = &mut self.threads[next as usize];
                thread.status = ThreadStatus::Running;
                thread.context.restore_to(cpu);
                self.current_thread = Some(next);
                true
            }
            (Some(current), None) => {
                let thread = &mut self.threads[current as usize];
                thread.context.save_from(cpu);
                if thread.status == ThreadStatus::Running {
                    thread.status = ThreadStatus::Ready;
                }
                self.current_thread = None;
                true
            }
            (None, None) => false,
        };
        self.swept.0 = (self.objects.changes(), self.waits);
        switched
    }

    fn pick_other(&self, chosen: ThreadId, priority: u32) -> Option<ThreadId> {
        self.live
            .iter()
            .map(|&id| (id, &self.threads[id as usize]))
            .filter(|&(id, t)| id != chosen && t.is_runnable() && t.priority >= priority && self.here(t))
            .min_by_key(|(_, t)| t.priority)
            .map(|(id, _)| id)
    }

    fn pick_next(&self) -> Option<ThreadId> {
        let best = self
            .live
            .iter()
            .map(|&id| &self.threads[id as usize])
            .filter(|t| t.is_runnable() && self.here(t))
            .map(|t| t.priority)
            .min()?;

        if let Some(current) = self.current_thread {
            let thread = &self.threads[current as usize];
            if thread.status == ThreadStatus::Running && thread.priority <= best {
                return Some(current);
            }
        }

        let start = self.current_thread.map_or(0, |id| id + 1);
        let ready = |&&id: &&ThreadId| {
            let t = &self.threads[id as usize];
            t.is_runnable() && t.priority == best && self.here(t)
        };
        self.live.iter().filter(|id| **id >= start).find(ready).or_else(|| self.live.iter().find(ready)).copied()
    }

    fn fire_timers(&mut self, tick: u64) -> bool {
        let mut fired = false;
        let objects = &self.objects;
        self.timers.retain(|&id| matches!(objects.get(id), Some(KObject::Timer(_))));
        for &id in &self.timers {
            if !matches!(self.objects.get(id), Some(KObject::Timer(timer)) if timer.fire_at.is_some_and(|at| at <= tick)) {
                continue;
            }
            if let Some(KObject::Timer(timer)) = self.objects.get_mut(id) {
                let Some(at) = timer.fire_at.filter(|&at| at <= tick) else { continue };
                self.timer_changes += 1;
                timer.signaled = true;
                timer.fire_at = (timer.interval > 0)
                    .then(|| at.saturating_add(timer.interval.saturating_mul((tick - at) / timer.interval + 1)));
                if timer.reset_type == ResetType::Pulse {
                    self.pulsed.push(id);
                }
                fired = true;
            }
        }
        fired
    }

    pub(crate) fn catch_up_timers(&mut self, tick: u64) {
        if !self.fire_timers(tick) {
            return;
        }
        self.reschedule_pending = true;
        let (threads, live) = (&self.threads, &self.live);
        let objects = &mut self.objects;
        self.pulsed.retain(|&id| {
            let waited = live.iter().map(|&t| &threads[t as usize]).any(|t| t.status == ThreadStatus::WaitSync && t.wait_objects.contains(&id));
            if !waited {
                if let Some(KObject::Timer(timer)) = objects.get_mut(id) {
                    timer.signaled = false;
                }
            }
            waited
        });
    }

    pub fn next_event(&self) -> Option<u64> {
        let blocked = || self.live.iter().map(|&id| &self.threads[id as usize]).filter(|t| t.status.is_blocked());
        let threads = blocked().filter_map(|t| t.wakeup_at);
        let timers = self.timers.iter().filter(|&&id| blocked().any(|t| t.wait_objects.contains(&id))).filter_map(|&id| {
            match self.objects.get(id) {
                Some(KObject::Timer(timer)) => timer.fire_at,
                _ => None,
            }
        });
        threads.chain(timers).min()
    }

    pub fn outlook(&self) -> Outlook {
        let key = (self.threads.changes, self.current_thread, self.core, self.two_cores, self.live.len(), crate::dual::active(2), self.timer_changes, self.timers.len());
        let reuse = !crate::dual::any_active();
        if let Some((seen, outlook)) = self.outlook.get().filter(|_| reuse) {
            if seen == key {
                return outlook;
            }
        }
        let (mut next, mut others, mut core1, mut core2) = (None::<u64>, false, false, false);
        let mut earliest = |tick: u64| next = Some(next.map_or(tick, |next| next.min(tick)));
        for &id in &self.live {
            let thread = &self.threads[id as usize];
            if thread.status.is_blocked() {
                if let Some(at) = thread.wakeup_at {
                    earliest(at);
                }
                for &object in thread.wait_objects.iter().filter(|object| self.timers.contains(object)) {
                    if let Some(KObject::Timer(sync::Timer { fire_at: Some(at), .. })) = self.objects.get(object) {
                        earliest(*at);
                    }
                }
            } else if thread.is_runnable() {
                others |= Some(id) != self.current_thread && self.here(thread);
                let core = core_of(thread);
                core1 |= self.two_cores && core == 1;
                core2 |= core == 2;
            }
        }
        let outlook = (next, others, core1, core2);
        self.outlook.set(reuse.then_some((key, outlook)));
        outlook
    }

    fn try_satisfy_wait(&mut self, id: ThreadId, tick: u64, moved: bool) -> bool {
        let thread = &self.threads[id as usize];
        if !thread.status.is_blocked() {
            return false;
        }

        let timed_out = thread.wakeup_at.is_some_and(|at| tick >= at);

        match thread.status {
            ThreadStatus::Sleeping => {
                if timed_out {
                    self.end_wait(id);
                    self.threads[id as usize].status = ThreadStatus::Ready;
                    return true;
                }
            }
            ThreadStatus::WaitSync => {
                let wait_all = thread.wait_all;
                let mut objects = thread.wait_objects.iter();
                let satisfied = moved && if wait_all {
                    objects.all(|&object| self.is_signaled(object, id))
                } else {
                    objects.any(|&object| self.is_signaled(object, id))
                };

                if satisfied {
                    let objects = thread.wait_objects.clone();
                    let index = if wait_all {
                        for &object in &objects {
                            self.acquire(object, id);
                        }
                        0
                    } else {
                        let index = objects.iter().position(|&object| self.is_signaled(object, id)).unwrap();
                        self.acquire(objects[index], id);
                        index
                    };
                    self.end_wait(id);
                    let thread = &mut self.threads[id as usize];
                    thread.wait_result = Some(WaitResult::Signaled(index));
                    thread.status = ThreadStatus::Ready;
                    return true;
                }

                if timed_out {
                    self.end_wait(id);
                    let thread = &mut self.threads[id as usize];
                    thread.wait_result = Some(WaitResult::TimedOut);
                    thread.status = ThreadStatus::Ready;
                    return true;
                }
            }
            ThreadStatus::WaitArbiter
                if timed_out => {
                    self.end_wait(id);
                    let thread = &mut self.threads[id as usize];
                    thread.wait_result = Some(WaitResult::TimedOut);
                    thread.status = ThreadStatus::Ready;
                    return true;
                }
            _ => {}
        }
        false
    }

    pub fn is_signaled(&self, object: ObjectId, waiter: ThreadId) -> bool {
        match self.objects.get(object) {
            Some(KObject::Event(event)) => event.signaled,
            Some(KObject::Timer(timer)) => timer.signaled,
            Some(KObject::Semaphore(semaphore)) => semaphore.count > 0,
            Some(KObject::Mutex(mutex)) => {
                mutex.owner.is_none() || mutex.owner == Some(waiter)
            }
            Some(KObject::Thread(id)) => {
                self.threads[*id as usize].status == ThreadStatus::Dead
            }
            Some(KObject::ClientSession(_)) | Some(KObject::ClientPort(_)) => true,
            Some(KObject::SharedMemory(_)) | Some(KObject::Process)
            | Some(KObject::ResourceLimit) | Some(KObject::AddressArbiter(_)) => true,
            None => true,
        }
    }

    fn acquire(&mut self, object: ObjectId, waiter: ThreadId) {
        match self.objects.get_mut(object) {
            Some(KObject::Event(event)) => {
                if event.reset_type == ResetType::OneShot {
                    event.signaled = false;
                }
            }
            Some(KObject::Timer(timer)) => {
                if timer.reset_type == ResetType::OneShot {
                    timer.signaled = false;
                }
            }
            Some(KObject::Semaphore(semaphore)) => semaphore.count -= 1,
            Some(KObject::Mutex(mutex)) => {
                mutex.owner = Some(waiter);
                mutex.lock_count += 1;
                if self.waited_on(object, Some(waiter)) {
                    self.priorities_stale = true;
                }
            }
            _ => {}
        }
    }

    pub(crate) fn changes(&self) -> u64 {
        self.threads.changes
    }

    pub(super) fn waited_on(&self, object: ObjectId, except: Option<ThreadId>) -> bool {
        self.live.iter().any(|&id| {
            let thread = &self.threads[id as usize];
            Some(id) != except && thread.status == ThreadStatus::WaitSync && thread.wait_objects.contains(&object)
        })
    }

    pub fn begin_wait(
        &mut self,
        objects: Vec<ObjectId>,
        wait_all: bool,
        timeout_ticks: Option<u64>,
        tick: u64,
    ) {
        let Some(id) = self.current_thread else { return };
        for &object in &objects {
            self.objects.add_ref(object);
        }
        let thread = &mut self.threads[id as usize];
        thread.wait_objects = objects;
        thread.wait_all = wait_all;
        thread.wakeup_at = timeout_ticks.map(|t| tick.saturating_add(t));
        thread.wait_result = None;
        thread.status = ThreadStatus::WaitSync;
        self.waits += 1;
        self.reschedule_pending = true;
        self.priorities_stale = true;
    }

    fn lend_priorities(&mut self) {
        for &id in &self.live {
            let thread = &mut self.threads[id as usize];
            thread.priority = thread.base_priority;
        }
        loop {
            let lent: Vec<(ThreadId, u32)> = self
                .live
                .iter()
                .map(|&id| &self.threads[id as usize])
                .filter(|waiter| waiter.status == ThreadStatus::WaitSync)
                .flat_map(|waiter| {
                    waiter.wait_objects.iter().filter_map(|&object| match self.objects.get(object) {
                        Some(KObject::Mutex(mutex)) => mutex.owner.map(|owner| (owner, waiter.priority)),
                        _ => None,
                    })
                })
                .filter(|&(owner, priority)| self.threads[owner as usize].priority > priority)
                .collect();
            if lent.is_empty() {
                return;
            }
            for (owner, priority) in lent {
                let thread = &mut self.threads[owner as usize];
                thread.priority = thread.priority.min(priority);
            }
        }
    }

    fn end_wait(&mut self, id: ThreadId) {
        for object in std::mem::take(&mut self.threads[id as usize].wait_objects) {
            self.objects.release(object);
        }
        self.threads[id as usize].clear_wait();
        self.priorities_stale = true;
    }

    pub fn others_ready(&self) -> bool {
        self.live.iter().any(|&id| Some(id) != self.current_thread && self.threads[id as usize].is_runnable() && self.here(&self.threads[id as usize]))
    }

    fn here(&self, thread: &Thread) -> bool {
        !self.two_cores || core_of(thread) == self.core
    }

    pub fn core1_ready(&self) -> bool {
        let key = (self.threads.changes, self.live.len(), self.two_cores);
        if let Some((seen, ready)) = self.core1.get().filter(|_| !crate::dual::any_active()) {
            if seen == key {
                return ready;
            }
        }
        let ready = self.two_cores && self.live.iter().map(|&id| &self.threads[id as usize]).any(|t| core_of(t) == 1 && t.is_runnable());
        self.core1.set(Some((key, ready)));
        ready
    }

    pub fn core2_ready(&self) -> bool {
        self.live.iter().map(|&id| &self.threads[id as usize]).any(|t| core_of(t) == 2 && t.is_runnable())
    }

    pub fn core_used(&self, processor: i32) -> bool {
        self.live.iter().any(|&id| self.threads[id as usize].processor_id == processor)
    }

    pub fn switch_core(&mut self, cpu: &mut Cpu, core: u8) {
        if let Some(current) = self.current_thread.take() {
            let thread = &mut self.threads[current as usize];
            thread.context.save_from(cpu);
            if thread.status == ThreadStatus::Running {
                thread.status = ThreadStatus::Ready;
            }
        }
        self.core = core;
        self.reschedule_pending = true;
    }

    pub fn next_thread_wakeup(&self) -> Option<u64> {
        self.live.iter().map(|&id| &self.threads[id as usize]).filter(|t| t.status.is_blocked()).filter_map(|t| t.wakeup_at).min()
    }

    pub fn sleep_current(&mut self, ticks: u64, tick: u64) {
        let Some(id) = self.current_thread else { return };
        let thread = &mut self.threads[id as usize];
        thread.clear_wait();
        thread.wakeup_at = Some(tick.saturating_add(ticks));
        thread.status = ThreadStatus::Sleeping;
        self.timeout_at(tick.saturating_add(ticks));
        self.reschedule_pending = true;
    }

    pub fn wake_early(&mut self, id: ThreadId, tick: u64) {
        let thread = &mut self.threads[id as usize];
        if thread.status == ThreadStatus::Sleeping {
            thread.wakeup_at = Some(tick);
            self.timeout_at(tick);
            self.reschedule_pending = true;
        }
    }

    pub(crate) fn timeout_at(&mut self, tick: u64) {
        self.swept.1 = self.swept.1.min(tick);
    }

    pub fn end_thread(&mut self, id: ThreadId) {
        self.waits += 1;
        self.end_wait(id);
        let thread = &mut self.threads[id as usize];
        let first = thread.status != ThreadStatus::Dead;
        if first {
            self.free_tls.push(thread.tls);
        }
        thread.status = ThreadStatus::Dead;
        thread.wait_result = None;
        thread.wait_syscall = None;
        match self.thread_objects.remove(&id) {
            Some(object) => self.objects.release(object),
            None if first => self.objects.ended_threads.push(id),
            None => {}
        }
        let held: Vec<ObjectId> = self
            .objects
            .iter()
            .filter(|(_, object)| matches!(object, KObject::Mutex(mutex) if mutex.owner == Some(id)))
            .map(|(object, _)| object)
            .collect();
        for object in held {
            if let Some(KObject::Mutex(mutex)) = self.objects.get_mut(object) {
                log::debug!("thread {} ended holding {}, it goes to whoever waits on it", self.threads[id as usize].name, mutex.name);
                mutex.owner = None;
                mutex.lock_count = 0;
            }
        }
        if self.current_thread == Some(id) {
            self.current_thread = None;
        }
        self.reschedule_pending = true;
    }

    pub fn signal_event(&mut self, object: ObjectId) {
        let waited = self.live.iter().map(|&id| &self.threads[id as usize]).any(|t| t.status == ThreadStatus::WaitSync && t.wait_objects.contains(&object));
        if let Some(KObject::Event(event)) = self.objects.get_mut(object) {
            if event.reset_type == ResetType::Pulse {
                if !waited {
                    return;
                }
                self.pulsed.push(object);
            }
            event.signaled = true;
            self.reschedule_pending = true;
        }
    }

    pub fn clear_event(&mut self, object: ObjectId) {
        if let Some(KObject::Event(event)) = self.objects.get_mut(object) {
            event.signaled = false;
        }
    }

    pub fn service_handle(&mut self, kept: &mut Option<ObjectId>, label: &str, make: impl FnOnce() -> KObject) -> Handle {
        let id = *kept.get_or_insert_with(|| {
            let id = self.objects.insert(make());
            self.objects.add_ref(id);
            id
        });
        self.handles.create(&mut self.objects, id, label)
    }

    pub fn create_event(&mut self, reset_type: ResetType, name: &str) -> (ObjectId, Handle) {
        let id = self
            .objects
            .insert(KObject::Event(sync::Event::new(reset_type, name)));
        let handle = self.handles.create(&mut self.objects, id, name);
        (id, handle)
    }

    pub fn describe_wait(&self, id: ThreadId) -> String {
        let thread = self.thread(id);
        match thread.status {
            ThreadStatus::Sleeping => match thread.wakeup_at {
                Some(at) => format!("sleeping until tick {at}"),
                None => "sleeping forever".into(),
            },
            ThreadStatus::WaitArbiter => format!(
                "arbiter on 0x{:08X}",
                thread.wait_address.unwrap_or(0)
            ),
            ThreadStatus::WaitSync => {
                let objects: Vec<String> = thread
                    .wait_objects
                    .iter()
                    .map(|&object| {
                        let label = self
                            .handles
                            .iter()
                            .find(|(_, id)| *id == object)
                            .map(|(handle, _)| self.handles.label(handle).to_owned())
                            .unwrap_or_else(|| "?".into());
                        let kind = self
                            .objects
                            .get(object)
                            .map_or("missing", |o| o.type_name());
                        let signalled = self.is_signaled(object, id);
                        let owner = match self.objects.get(object) {
                            Some(KObject::Mutex(mutex)) => match mutex.owner {
                                Some(owner) => {
                                    let holder = self.thread(owner);
                                    let dead = if holder.status == ThreadStatus::Dead { " (dead)" } else { "" };
                                    format!(" held by {}{dead}", holder.name)
                                }
                                None => String::new(),
                            },
                            _ => String::new(),
                        };
                        format!("{label}:{kind}{owner}{}", if signalled { "(ready)" } else { "" })
                    })
                    .collect();
                format!(
                    "waiting for {} of [{}]",
                    if thread.wait_all { "all" } else { "any" },
                    objects.join(", ")
                )
            }
            other => format!("{other:?}"),
        }
    }

    pub fn live_thread_count(&self) -> usize {
        self.threads
            .iter()
            .filter(|t| t.status != ThreadStatus::Dead)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_that_ends_lets_go_of_its_mutexes() {
        let mut kernel = Kernel::new(0, MemoryRegion::Application, 0x1400_0000);
        let holder = kernel.create_thread("holder", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        let waiter = kernel.create_thread("waiter", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        let mut mutex = sync::Mutex::new("Mutex");
        mutex.owner = Some(holder);
        mutex.lock_count = 2;
        let object = kernel.objects.insert(KObject::Mutex(mutex));
        kernel.objects.add_ref(object);
        kernel.objects.add_ref(object);
        let thread = &mut kernel.threads[waiter as usize];
        thread.wait_objects = vec![object];
        thread.status = ThreadStatus::WaitSync;
        let mut cpu = Cpu::new();

        kernel.schedule(&mut cpu, 0);
        assert_eq!(kernel.thread(waiter).status, ThreadStatus::WaitSync);

        kernel.end_thread(holder);
        assert_eq!(kernel.thread(holder).status, ThreadStatus::Dead);
        let Some(KObject::Mutex(mutex)) = kernel.objects.get(object) else { panic!("the mutex is gone") };
        assert_eq!((mutex.owner, mutex.lock_count), (None, 0));

        kernel.schedule(&mut cpu, 1);
        let thread = kernel.thread(waiter);
        assert!(!thread.status.is_blocked());
        assert!(matches!(thread.wait_result, Some(WaitResult::Signaled(0))));
        let Some(KObject::Mutex(mutex)) = kernel.objects.get(object) else { panic!("the mutex is gone") };
        assert_eq!((mutex.owner, mutex.lock_count), (Some(waiter), 1));
    }

    #[test]
    fn an_ended_thread_lets_go_of_its_object() {
        let mut kernel = Kernel::new(0, MemoryRegion::Application, 0x1400_0000);
        let before = kernel.objects.iter().count();
        let closed = kernel.create_thread("closed", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        let handle = kernel.thread_handle(closed);
        assert!(kernel.handles.close(&mut kernel.objects, handle));
        let held = kernel.create_thread("held", 0x0010_0000, 0x0FF0_0000, 0, 0x30, 0);
        let handle = kernel.thread_handle(held);
        assert_eq!(kernel.objects.iter().count(), before + 2);

        kernel.end_thread(closed);
        kernel.end_thread(held);
        assert_eq!(kernel.objects.iter().count(), before + 1);
        let object = kernel.handles.resolve(handle).unwrap();
        assert!(kernel.is_signaled(object, closed));
        assert!(kernel.handles.close(&mut kernel.objects, handle));
        assert_eq!(kernel.objects.iter().count(), before);

        let made = kernel.threads.len();
        let next = [0, 1].map(|_| kernel.create_thread("next", 0x0010_0000, 0x0FE0_0000, 0, 0x30, 0));
        assert_eq!(kernel.threads.len(), made);
        assert!(next.contains(&closed) && next.contains(&held));
        assert_eq!(next.map(|id| kernel.thread(id).guest_id), [2, 3]);
        assert_eq!(kernel.thread(closed).status, ThreadStatus::Ready);
    }

    #[test]
    fn a_mutex_holder_runs_at_its_waiters_priority() {
        let mut kernel = Kernel::new(0, MemoryRegion::Application, 0x1400_0000);
        let low = kernel.create_thread("low", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        let middle = kernel.create_thread("middle", 0x0010_0000, 0x0FF0_0000, 0, 0x28, 0);
        let high = kernel.create_thread("high", 0x0010_0000, 0x0FE0_0000, 0, 0x20, 0);
        let mut mutex = sync::Mutex::new("Mutex");
        mutex.owner = Some(low);
        mutex.lock_count = 1;
        let object = kernel.objects.insert(KObject::Mutex(mutex));
        kernel.objects.add_ref(object);
        kernel.current_thread = Some(high);
        kernel.begin_wait(vec![object], false, None, 0);
        kernel.current_thread = None;
        let mut cpu = Cpu::new();
        kernel.schedule(&mut cpu, 0);
        assert_eq!(kernel.thread(low).priority, 0x20);
        assert_eq!(kernel.current_thread, Some(low));
        assert_eq!(kernel.thread(middle).status, ThreadStatus::Ready);

        let Some(KObject::Mutex(mutex)) = kernel.objects.get_mut(object) else { panic!("the mutex is gone") };
        mutex.owner = None;
        mutex.lock_count = 0;
        kernel.priorities_stale = true;
        kernel.schedule(&mut cpu, 1);
        assert_eq!(kernel.thread(low).priority, 0x30);
        assert_eq!(kernel.current_thread, Some(high));
    }
}

fn core_of(thread: &Thread) -> u8 {
    match thread.processor_id {
        1 => 1,
        2 if crate::dual::active(2) => 2,
        _ => 0,
    }
}
