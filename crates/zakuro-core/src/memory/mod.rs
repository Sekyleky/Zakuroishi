pub mod config;
pub mod physical;

use std::collections::{BTreeMap, HashMap};

use zakuro_common::memory_map::*;
use zakuro_common::VAddr;
use zakuro_cpu::Bus;

pub use physical::{MemoryRegion, PhysicalBlock, PhysicalMemory};

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct Permission: u32 {
        const READ = 1;
        const WRITE = 2;
        const EXECUTE = 4;
    }
}

impl Permission {
    pub const RW: Permission = Permission::READ.union(Permission::WRITE);
    pub const RX: Permission = Permission::READ.union(Permission::EXECUTE);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u32)]
pub enum MemoryState {
    Free = 0,
    Reserved = 1,
    Io = 2,
    Static = 3,
    Code = 4,
    Private = 5,
    Shared = 6,
    Continuous = 7,
    Aliased = 8,
    Alias = 9,
    AliasCode = 10,
    Locked = 11,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Mapping {
    pub base: VAddr,
    pub size: u32,
    pub paddr: u32,
    pub permission: Permission,
    pub state: MemoryState,
}

#[derive(Debug, Clone, Copy)]
pub struct MemoryInfo {
    pub base: VAddr,
    pub size: u32,
    pub permission: u32,
    pub state: u32,
}

pub struct Memory {
    pub phys: PhysicalMemory,

    read_table: Vec<*mut u8>,
    write_table: Vec<*mut u8>,
    cpu_read_table: Vec<*mut u8>,
    guards: BTreeMap<VAddr, VAddr>,
    cpu_write_table: Vec<*mut u8>,
    mapped: [bool; PAGE_TABLE_ENTRIES / BLOCK],
    write_guards: BTreeMap<VAddr, VAddr>,
    gpu_sync: Option<GpuSync>,

    mappings: BTreeMap<VAddr, Mapping>,

    faults: BTreeMap<VAddr, u32>,
    faulted: u64,

    write_log: Option<Box<WriteLog>>,

    watched: zakuro_common::hash::IntMap<u32, u64>,
    watches: u64,
    speculation: Option<Speculation>,
}

struct Speculation {
    allocation: (Vec<bool>, [(u32, u32); 3]),
    tables: Option<[Vec<*mut u8>; 2]>,
    guards: BTreeMap<VAddr, VAddr>,
    write_guards: BTreeMap<VAddr, VAddr>,
    mappings: BTreeMap<VAddr, Mapping>,
    watched: zakuro_common::hash::IntMap<u32, u64>,
    watches: u64,
    faults: BTreeMap<VAddr, u32>,
    faulted: u64,
}

#[derive(Default)]
struct WriteLog {
    old: HashMap<VAddr, u8>,
    overflowed: bool,
    all: bool,
}

const MOST_LOGGED: usize = 1024;

#[derive(Debug, Clone, Copy)]
pub struct GpuSync {
    pub gpu: *mut (),
    pub linear_base: u32,
    pub sync: unsafe fn(gpu: *mut (), linear_base: u32, memory: &mut Memory, addr: VAddr, len: u32),
    pub sync_write: unsafe fn(gpu: *mut (), linear_base: u32, memory: &mut Memory, addr: VAddr, len: u32),
}

// SAFETY: page table pointers point into allocations phys owns and never reallocates
unsafe impl Send for Memory {}

// save-state format: FCRAM, VRAM, DSP, AXI WRAM, in this order
pub(crate) fn put_in(memories: &mut [Vec<u8>; 4], page: u32, bytes: &[u8]) {
    let bases = [FCRAM_PADDR, VRAM_PADDR, DSP_RAM_PADDR, AXI_WRAM_PADDR];
    for (memory, base) in memories.iter_mut().zip(bases) {
        let at = page.wrapping_sub(base) as usize;
        if let Some(into) = memory.get_mut(at..at.saturating_add(bytes.len())) {
            into.copy_from_slice(bytes);
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct MapState {
    mappings: Vec<Mapping>,
    pages: Vec<(u32, u32, u32)>,
    allocated: Vec<bool>,
    regions: [(u32, u32); 3],
}

fn varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

const BLOCK: usize = 512;

const NO_PAGE: u32 = u32::MAX;

impl Memory {
    pub(crate) fn write_map(&self, out: Vec<u8>) -> postcard::Result<Vec<u8>> {
        let paddr = |pointer: *mut u8| if pointer.is_null() { NO_PAGE } else { self.phys.paddr_of(pointer).unwrap_or(NO_PAGE) };
        let (mut pages, mut count) = (Vec::with_capacity(1 << 18), 0);
        for page in self.mapped_blocks().flatten() {
            let (read, write) = (self.read_table[page], self.write_table[page]);
            if !read.is_null() || !write.is_null() {
                count += 1;
                [page as u32, paddr(read), paddr(write)].into_iter().for_each(|value| varint(&mut pages, value));
            }
        }
        let mappings: Vec<&Mapping> = self.mappings.values().collect();
        let mut out = postcard::to_extend(&mappings, out)?;
        varint(&mut out, count);
        out.extend_from_slice(&pages);
        let (allocated, regions) = self.phys.allocation();
        varint(&mut out, allocated.len() as u32);
        out.extend(allocated.iter().map(|&used| used as u8));
        postcard::to_extend(&regions, out)
    }

    fn mapped_blocks(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        self.mapped.iter().enumerate().filter(|(_, &mapped)| mapped).map(|(block, _)| block * BLOCK..(block + 1) * BLOCK)
    }

    pub(crate) fn check_map(&self, state: &MapState) -> Result<(), String> {
        if state.allocated.len() != self.phys.allocation().0.len() {
            return Err("the console's memory is not the size the state has".into());
        }
        for &(page, read, write) in &state.pages {
            if page as usize >= PAGE_TABLE_ENTRIES {
                return Err("a page of the state is past the memory map".into());
            }
            for paddr in [read, write] {
                if paddr != NO_PAGE && self.phys.host_slice(paddr, PAGE_SIZE).is_none() {
                    return Err(format!("the state maps a page to 0x{paddr:08X}, where there is no memory"));
                }
            }
        }
        Ok(())
    }

    pub fn load_map(&mut self, state: MapState) -> Result<(), String> {
        self.note_map_change();
        if !self.phys.set_allocation(state.allocated, state.regions) {
            return Err("the console's memory is not the size the state has".into());
        }
        for table in [&mut self.read_table, &mut self.write_table, &mut self.cpu_read_table, &mut self.cpu_write_table] {
            table.fill(std::ptr::null_mut());
        }
        self.guards.clear();
        self.write_guards.clear();
        self.watched.clear();
        self.gpu_sync = None;
        self.faults.clear();
        for (page, read, write) in state.pages {
            let page = page as usize;
            if page >= PAGE_TABLE_ENTRIES {
                return Err("a page of the state is past the memory map".into());
            }
            for (paddr, tables) in [(read, [0, 2]), (write, [1, 3])] {
                if paddr == NO_PAGE {
                    continue;
                }
                let Some(host) = self.phys.host_slice_mut(paddr, PAGE_SIZE) else {
                    return Err(format!("the state maps a page to 0x{paddr:08X}, where there is no memory"));
                };
                let pointer = host.as_mut_ptr();
                self.mapped[page / BLOCK] = true;
                for table in tables {
                    [&mut self.read_table, &mut self.write_table, &mut self.cpu_read_table, &mut self.cpu_write_table][table][page] = pointer;
                }
            }
        }
        self.mappings = state.mappings.into_iter().map(|mapping| (mapping.base, mapping)).collect();
        Ok(())
    }

    pub fn new(new3ds: bool, app_bytes: u32) -> Memory {
        Memory {
            phys: PhysicalMemory::new(new3ds, app_bytes),
            read_table: vec![std::ptr::null_mut(); PAGE_TABLE_ENTRIES],
            write_table: vec![std::ptr::null_mut(); PAGE_TABLE_ENTRIES],
            cpu_read_table: vec![std::ptr::null_mut(); PAGE_TABLE_ENTRIES],
            guards: BTreeMap::new(),
            cpu_write_table: vec![std::ptr::null_mut(); PAGE_TABLE_ENTRIES],
            mapped: [false; PAGE_TABLE_ENTRIES / BLOCK],
            write_guards: BTreeMap::new(),
            gpu_sync: None,
            mappings: BTreeMap::new(),
            faults: BTreeMap::new(),
            faulted: 0,
            write_log: None,
            watched: zakuro_common::hash::IntMap::default(),
            watches: 0,
            speculation: None,
        }
    }

    pub fn begin_speculation(&mut self) {
        assert!(self.speculation.is_none());
        self.speculation = Some(Speculation {
            allocation: {
                let (allocated, regions) = self.phys.allocation();
                (allocated.to_vec(), regions)
            },
            tables: None,
            guards: self.guards.clone(),
            write_guards: self.write_guards.clone(),
            mappings: self.mappings.clone(),
            watched: self.watched.clone(),
            watches: self.watches,
            faults: self.faults.clone(),
            faulted: self.faulted,
        });
        self.phys.begin_speculation();
        self.cpu_write_table.fill(std::ptr::null_mut());
    }

    pub fn rollback_speculation(&mut self) {
        let Some(snapshot) = self.speculation.take() else { return };
        self.phys.end_speculation(true);
        assert!(self.phys.set_allocation(snapshot.allocation.0, snapshot.allocation.1));
        if let Some([read, write]) = snapshot.tables {
            self.read_table.copy_from_slice(&read);
            self.write_table.copy_from_slice(&write);
        }
        self.guards = snapshot.guards;
        self.write_guards = snapshot.write_guards;
        self.mappings = snapshot.mappings;
        self.watched = snapshot.watched;
        self.watches = snapshot.watches;
        self.faults = snapshot.faults;
        self.faulted = snapshot.faulted;
        self.restore_cpu_tables();
    }

    pub fn commit_speculation(&mut self) {
        if self.speculation.is_none() { return }
        self.phys.end_speculation(false);
        self.speculation = None;
    }

    pub(crate) fn next_undo(&mut self) -> HashMap<u32, Box<[u8]>> {
        self.speculation.get_or_insert_with(|| Speculation {
            allocation: Default::default(),
            tables: Some(Default::default()),
            guards: BTreeMap::new(),
            write_guards: BTreeMap::new(),
            mappings: BTreeMap::new(),
            watched: Default::default(),
            watches: 0,
            faults: BTreeMap::new(),
            faulted: 0,
        });
        for block in 0..self.mapped.len() {
            if self.mapped[block] {
                self.cpu_write_table[block * BLOCK..(block + 1) * BLOCK].fill(std::ptr::null_mut());
            }
        }
        self.phys.next_speculation()
    }

    pub(crate) fn undo_size(&self) -> usize {
        self.phys.noted().map_or(0, |pages| pages.len() * PAGE_SIZE as usize)
    }

    pub(crate) fn each_undo(&self, mut put: impl FnMut(u32, &[u8])) {
        self.phys.noted().into_iter().flatten().for_each(|(&page, bytes)| put(page, bytes));
    }

    pub(crate) fn undo(&mut self) {
        self.phys.end_speculation(true);
        self.end_undo();
    }

    pub(crate) fn end_undo(&mut self) {
        self.phys.end_speculation(false);
        self.speculation = None;
    }

    pub(crate) fn put_page(&mut self, page: u32, bytes: &[u8]) {
        if let Some(memory) = self.phys.host_slice_mut(page, bytes.len() as u32) {
            memory.copy_from_slice(bytes);
        }
    }

    fn note_map_change(&mut self) {
        if self.speculation.as_ref().is_some_and(|s| s.tables.is_none()) {
            self.speculation.as_mut().unwrap().tables = Some([self.read_table.clone(), self.write_table.clone()]);
        }
    }

    fn restore_cpu_tables(&mut self) {
        self.cpu_read_table.copy_from_slice(&self.read_table);
        self.cpu_write_table.copy_from_slice(&self.write_table);
        for (&from, &to) in &self.guards {
            self.cpu_read_table[(from >> PAGE_BITS) as usize..=((to - 1) >> PAGE_BITS) as usize].fill(std::ptr::null_mut());
        }
        for (&from, &to) in &self.write_guards {
            self.cpu_write_table[(from >> PAGE_BITS) as usize..=((to - 1) >> PAGE_BITS) as usize].fill(std::ptr::null_mut());
        }
        for &page in self.watched.keys() {
            for addr in aliases(&self.mappings, page) {
                self.cpu_write_table[(addr >> PAGE_BITS) as usize] = std::ptr::null_mut();
            }
        }
    }

    pub fn watch_physical(&mut self, paddr: u32, len: u32) -> u64 {
        self.watches += 1;
        let watch = self.watches;
        for page in physical_pages(paddr, len) {
            if let std::collections::hash_map::Entry::Vacant(entry) = self.watched.entry(page) {
                entry.insert(watch);
                for vaddr in aliases(&self.mappings, page) {
                    self.cpu_write_table[(vaddr >> PAGE_BITS) as usize] = std::ptr::null_mut();
                }
            }
        }
        watch
    }

    pub fn unchanged_physical(&self, paddr: u32, len: u32, watch: u64) -> bool {
        physical_pages(paddr, len).all(|page| self.watched.get(&page).is_some_and(|&since| since <= watch))
    }

    pub(crate) fn wrote_physical(&mut self, paddr: u32, len: u32) {
        if self.watched.is_empty() {
            return;
        }
        for page in physical_pages(paddr, len) {
            if self.watched.remove(&page).is_some() {
                for vaddr in aliases(&self.mappings, page) {
                    let index = (vaddr >> PAGE_BITS) as usize;
                    if self.speculation.is_none() && !guarded_page(&self.write_guards, index) {
                        self.cpu_write_table[index] = self.write_table[index];
                    }
                }
            }
        }
    }

    fn wrote_page(&mut self, vaddr: VAddr) {
        if self.watched.is_empty() {
            return;
        }
        let pointer = self.write_table[(vaddr >> PAGE_BITS) as usize];
        if let Some(paddr) = (!pointer.is_null()).then(|| self.phys.paddr_of(pointer)).flatten() {
            self.wrote_physical(paddr, 1);
        }
    }

    fn watched_page(&self, index: usize) -> bool {
        let pointer = self.write_table[index];
        !self.watched.is_empty()
            && !pointer.is_null()
            && self.phys.paddr_of(pointer).is_some_and(|paddr| self.watched.contains_key(&(paddr >> PAGE_BITS)))
    }

    pub(crate) fn log_writes(&mut self) {
        self.write_log = Some(Box::default());
    }

    pub(crate) fn stop_logging_writes(&mut self) {
        self.write_log = None;
    }

    pub(crate) fn log_all_writes(&mut self) {
        self.write_log = Some(Box::new(WriteLog { all: true, ..WriteLog::default() }));
    }

    pub(crate) fn logging_writes(&self) -> bool {
        self.write_log.is_some()
    }

    pub(crate) fn undo_writes(&mut self) {
        let Some(log) = self.write_log.take() else { return };
        for (&addr, &old) in &log.old {
            self.write_bytes(addr, &[old]);
        }
        self.log_all_writes();
    }

    pub(crate) fn logged_old(&self) -> Vec<(VAddr, u8)> {
        self.write_log.as_ref().map_or_else(Vec::new, |log| log.old.iter().map(|(&addr, &old)| (addr, old)).collect())
    }

    #[inline]
    pub(crate) fn logged_any(&self) -> bool {
        self.write_log.as_ref().is_some_and(|log| !log.old.is_empty())
    }

    pub(crate) fn logged_old_at(&self, addr: VAddr) -> Option<u8> {
        self.write_log.as_ref().and_then(|log| log.old.get(&addr).copied())
    }

    pub(crate) fn faulted(&self) -> u64 {
        self.faulted
    }

    pub(crate) fn writes_undone(&mut self, skip: std::ops::Range<VAddr>) -> bool {
        let Some(log) = self.write_log.take() else { return false };
        let undone = !log.overflowed
            && log.old.iter().all(|(&addr, &old)| {
                let mut now = [0u8];
                skip.contains(&addr) || {
                    self.read_bytes(addr, &mut now);
                    now[0] == old
                }
            });
        self.write_log = Some(log);
        undone
    }

    #[cold]
    fn note_write(&mut self, addr: VAddr, len: usize) {
        let mut old = [0u8; 4];
        self.read_bytes(addr, &mut old[..len]);
        let Some(log) = &mut self.write_log else { return };
        for (offset, byte) in old[..len].iter().enumerate() {
            if log.old.len() >= MOST_LOGGED && !log.all {
                log.overflowed = true;
                return;
            }
            log.old.entry(addr.wrapping_add(offset as u32)).or_insert(*byte);
        }
    }

    pub fn map(
        &mut self,
        vaddr: VAddr,
        paddr: u32,
        size: u32,
        permission: Permission,
        state: MemoryState,
    ) {
        self.note_map_change();
        let vaddr = vaddr & !PAGE_MASK;
        let size = (size + PAGE_MASK) & !PAGE_MASK;

        for page in 0..size / PAGE_SIZE {
            let page_vaddr = vaddr + page * PAGE_SIZE;
            let page_paddr = paddr + page * PAGE_SIZE;
            let Some(host) = self.phys.host_slice_untracked(page_paddr, PAGE_SIZE) else {
                log::error!("map: no physical memory at 0x{page_paddr:08X}");
                continue;
            };
            let ptr = host.as_mut_ptr();
            let index = (page_vaddr >> PAGE_BITS) as usize;
            self.mapped[index / BLOCK] = true;
            if permission.contains(Permission::READ) {
                self.read_table[index] = ptr;
                if !guarded_page(&self.guards, index) {
                    self.cpu_read_table[index] = ptr;
                }
            }
            if permission.contains(Permission::WRITE) {
                self.write_table[index] = ptr;
                if self.speculation.is_none() && !guarded_page(&self.write_guards, index) && !self.watched.contains_key(&(page_paddr >> PAGE_BITS)) {
                    self.cpu_write_table[index] = ptr;
                }
            }
        }

        self.mappings.insert(
            vaddr,
            Mapping {
                base: vaddr,
                size,
                paddr,
                permission,
                state,
            },
        );
    }

    pub fn mirror(&mut self, destination: VAddr, source: VAddr, size: u32) -> bool {
        let size = (size + PAGE_MASK) & !PAGE_MASK;
        let mut done = 0;
        while done < size {
            let from = source + done;
            let Some(mapping) = self.mapping_at(from).copied() else {
                log::warn!("mirror: source 0x{from:08X} is not mapped");
                return false;
            };
            let offset = from - mapping.base;
            let chunk = (mapping.size - offset).min(size - done);
            self.map(
                destination + done,
                mapping.paddr + offset,
                chunk,
                mapping.permission | Permission::RW,
                MemoryState::Alias,
            );
            done += chunk;
        }
        true
    }

    pub fn unmap(&mut self, vaddr: VAddr, size: u32) {
        self.note_map_change();
        for page in 0..size / PAGE_SIZE {
            let index = ((vaddr + page * PAGE_SIZE) >> PAGE_BITS) as usize;
            self.read_table[index] = std::ptr::null_mut();
            self.write_table[index] = std::ptr::null_mut();
            self.cpu_read_table[index] = std::ptr::null_mut();
            self.cpu_write_table[index] = std::ptr::null_mut();
        }
        let end = vaddr as u64 + size as u64;
        let touched: Vec<Mapping> = self
            .mappings
            .values()
            .filter(|m| (m.base as u64) < end && (vaddr as u64) < m.base as u64 + m.size as u64)
            .copied()
            .collect();
        for m in touched {
            self.mappings.remove(&m.base);
            if m.base < vaddr {
                self.mappings.insert(m.base, Mapping { size: vaddr - m.base, ..m });
            }
            let m_end = m.base as u64 + m.size as u64;
            if m_end > end {
                let base = end as u32;
                self.mappings.insert(
                    base,
                    Mapping { base, size: (m_end - end) as u32, paddr: m.paddr + (base - m.base), ..m },
                );
            }
        }
    }

    pub fn mapping_at(&self, vaddr: VAddr) -> Option<&Mapping> {
        self.mappings
            .range(..=vaddr)
            .next_back()
            .map(|(_, m)| m)
            .filter(|m| vaddr < m.base.wrapping_add(m.size))
    }

    pub fn query(&self, vaddr: VAddr) -> MemoryInfo {
        if let Some(m) = self.mapping_at(vaddr) {
            return MemoryInfo {
                base: m.base,
                size: m.size,
                permission: m.permission.bits(),
                state: m.state as u32,
            };
        }

        let start = self
            .mappings
            .range(..=vaddr)
            .next_back()
            .map(|(_, m)| m.base.wrapping_add(m.size))
            .unwrap_or(0);
        let end = self
            .mappings
            .range(vaddr..)
            .next()
            .map(|(&base, _)| base)
            .unwrap_or(0xFFFF_F000);

        MemoryInfo {
            base: start,
            size: end.wrapping_sub(start),
            permission: 0,
            state: MemoryState::Free as u32,
        }
    }

    pub fn mappings(&self) -> impl Iterator<Item = &Mapping> {
        self.mappings.values()
    }

    pub fn write32_privileged(&mut self, vaddr: VAddr, value: u32) -> bool {
        for address in [vaddr, vaddr.wrapping_add(3)] {
            let pointer = self.read_table[(address >> PAGE_BITS) as usize];
            if let Some(paddr) = (!pointer.is_null()).then(|| self.phys.paddr_of(pointer)).flatten() {
                self.phys.note_write(paddr, 1);
                self.wrote_physical(paddr, 1);
            }
        }
        let offset = (vaddr & PAGE_MASK) as usize;
        if offset > PAGE_SIZE as usize - 4 {
            let bytes = value.to_le_bytes();
            for (i, byte) in bytes.iter().enumerate() {
                let address = vaddr.wrapping_add(i as u32);
                let ptr = self.read_table[(address >> PAGE_BITS) as usize];
                if ptr.is_null() {
                    return false;
                }
                unsafe { *ptr.add((address & PAGE_MASK) as usize) = *byte };
            }
            return true;
        }

        let ptr = self.read_table[(vaddr >> PAGE_BITS) as usize];
        if ptr.is_null() {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(value.to_le_bytes().as_ptr(), ptr.add(offset), 4);
        }
        true
    }

    pub fn is_executable(&self, vaddr: VAddr) -> bool {
        !self.read_table[(vaddr >> PAGE_BITS) as usize].is_null()
    }

    pub fn is_readable(&self, vaddr: VAddr, size: u32) -> bool {
        (0..size.div_ceil(PAGE_SIZE)).all(|page| {
            let index = ((vaddr.wrapping_add(page * PAGE_SIZE)) >> PAGE_BITS) as usize;
            !self.read_table[index].is_null()
        })
    }

    pub fn is_writable(&self, vaddr: VAddr, size: u32) -> bool {
        (0..size.div_ceil(PAGE_SIZE)).all(|page| {
            let index = ((vaddr.wrapping_add(page * PAGE_SIZE)) >> PAGE_BITS) as usize;
            !self.write_table[index].is_null()
        })
    }

    pub fn read_bytes(&mut self, vaddr: VAddr, out: &mut [u8]) {
        let mut done = 0usize;
        while done < out.len() {
            let addr = vaddr.wrapping_add(done as u32);
            let offset = (addr & PAGE_MASK) as usize;
            let chunk = (PAGE_SIZE as usize - offset).min(out.len() - done);
            match self.page_read(addr) {
                Some(page) => out[done..done + chunk]
                    .copy_from_slice(&page[offset..offset + chunk]),
                None => {
                    self.note_fault(addr);
                    out[done..done + chunk].fill(0);
                }
            }
            done += chunk;
        }
    }

    pub fn write_bytes(&mut self, vaddr: VAddr, data: &[u8]) {
        let mut done = 0usize;
        while done < data.len() {
            let addr = vaddr.wrapping_add(done as u32);
            let offset = (addr & PAGE_MASK) as usize;
            let chunk = (PAGE_SIZE as usize - offset).min(data.len() - done);
            self.note_speculative_write(addr, chunk as u32);
            match self.page_write(addr) {
                Some(page) => {
                    page[offset..offset + chunk].copy_from_slice(&data[done..done + chunk]);
                    self.wrote_page(addr);
                }
                None => self.note_fault(addr),
            }
            done += chunk;
        }
    }

    pub fn write_physical(&mut self, paddr: u32, data: &[u8]) -> bool {
        self.wrote_physical(paddr, data.len() as u32);
        match self.phys.host_slice_mut(paddr, data.len() as u32) {
            Some(slice) => {
                slice.copy_from_slice(data);
                true
            }
            None => {
                log::error!(
                    "write of {} bytes to unbacked physical address 0x{paddr:08X}",
                    data.len()
                );
                false
            }
        }
    }

    pub fn read_physical(&mut self, paddr: u32, out: &mut [u8]) -> bool {
        match self.phys.host_slice(paddr, out.len() as u32) {
            Some(slice) => {
                out.copy_from_slice(slice);
                true
            }
            None => {
                out.fill(0);
                false
            }
        }
    }

    pub fn zero_physical(&mut self, paddr: u32, size: u32) -> bool {
        self.wrote_physical(paddr, size);
        match self.phys.host_slice_mut(paddr, size) {
            Some(slice) => {
                slice.fill(0);
                true
            }
            None => {
                log::error!("zeroing unbacked physical address 0x{paddr:08X}");
                false
            }
        }
    }

    pub fn read_cstring(&mut self, vaddr: VAddr, max: usize) -> String {
        let mut bytes = Vec::new();
        for i in 0..max {
            let b = self.read8(vaddr.wrapping_add(i as u32));
            if b == 0 {
                break;
            }
            bytes.push(b);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[inline(always)]
    pub(crate) fn page_read(&self, addr: VAddr) -> Option<&[u8]> {
        let ptr = self.read_table[(addr >> PAGE_BITS) as usize];
        if ptr.is_null() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(ptr, PAGE_SIZE as usize) })
    }

    #[inline(always)]
    fn page_write(&mut self, addr: VAddr) -> Option<&mut [u8]> {
        let ptr = self.write_table[(addr >> PAGE_BITS) as usize];
        if ptr.is_null() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts_mut(ptr, PAGE_SIZE as usize) })
    }

    pub fn page_tables(&self) -> (*const *mut u8, *const *mut u8) {
        (self.cpu_read_table.as_ptr(), self.cpu_write_table.as_ptr())
    }

    pub fn guard_cpu_reads(&mut self, vaddr: VAddr, len: u32) {
        add_guard(&mut self.guards, &mut self.cpu_read_table, vaddr, len);
    }

    pub fn guard_cpu_writes(&mut self, vaddr: VAddr, len: u32) {
        add_guard(&mut self.write_guards, &mut self.cpu_write_table, vaddr, len);
    }

    pub unsafe fn set_gpu_sync(&mut self, sync: GpuSync) {
        self.gpu_sync = Some(sync);
    }

    pub fn clear_gpu_sync(&mut self) {
        self.gpu_sync = None;
    }

    #[inline(always)]
    fn cpu_page_read(&mut self, addr: VAddr, len: u32) -> Option<&[u8]> {
        let ptr = self.cpu_read_table[(addr >> PAGE_BITS) as usize];
        if ptr.is_null() {
            return self.cpu_page_read_guarded(addr, len);
        }
        Some(unsafe { std::slice::from_raw_parts(ptr, PAGE_SIZE as usize) })
    }

    #[cold]
    fn cpu_page_read_guarded(&mut self, addr: VAddr, len: u32) -> Option<&[u8]> {
        self.unguard(addr, len);
        self.page_read(addr)
    }

    fn unguard(&mut self, addr: VAddr, len: u32) {
        let Some(sync) = self.gpu_sync else { return };
        for (from, to) in take_guards(&mut self.guards, addr, len) {
            unsafe { (sync.sync)(sync.gpu, sync.linear_base, self, from, to - from) };
            for index in (from >> PAGE_BITS) as usize..=((to - 1) >> PAGE_BITS) as usize {
                if !guarded_page(&self.guards, index) {
                    self.cpu_read_table[index] = self.read_table[index];
                }
            }
        }
    }

    #[inline(always)]
    fn cpu_page_write(&mut self, addr: VAddr, len: u32) -> Option<&mut [u8]> {
        let ptr = self.cpu_write_table[(addr >> PAGE_BITS) as usize];
        if ptr.is_null() {
            return self.cpu_page_write_guarded(addr, len);
        }
        Some(unsafe { std::slice::from_raw_parts_mut(ptr, PAGE_SIZE as usize) })
    }

    #[cold]
    fn cpu_page_write_guarded(&mut self, addr: VAddr, len: u32) -> Option<&mut [u8]> {
        self.wrote_page(addr);
        self.unguard_writes(addr, len);
        self.note_speculative_write(addr, len);
        let index = (addr >> PAGE_BITS) as usize;
        if !guarded_page(&self.write_guards, index) && !self.watched_page(index) {
            self.cpu_write_table[index] = self.write_table[index];
        }
        self.page_write(addr)
    }

    #[cold]
    fn note_speculative_write(&mut self, addr: VAddr, len: u32) {
        if self.speculation.is_none() { return }
        let ptr = self.write_table[(addr >> PAGE_BITS) as usize];
        if let Some(base) = self.phys.paddr_of(ptr) {
            self.phys.note_write(base + (addr & PAGE_MASK), len);
        }
    }

    fn unguard_writes(&mut self, addr: VAddr, len: u32) {
        let Some(sync) = self.gpu_sync else { return };
        for (from, to) in take_guards(&mut self.write_guards, addr, len) {
            unsafe { (sync.sync_write)(sync.gpu, sync.linear_base, self, from, to - from) };
            for index in (from >> PAGE_BITS) as usize..=((to - 1) >> PAGE_BITS) as usize {
                if self.speculation.is_none() && !guarded_page(&self.write_guards, index) && !self.watched_page(index) {
                    self.cpu_write_table[index] = self.write_table[index];
                }
            }
        }
    }

    pub fn plain_read32(&self, addr: VAddr) -> Option<u32> {
        let offset = (addr & PAGE_MASK) as usize;
        let ptr = self.cpu_read_table[(addr >> PAGE_BITS) as usize];
        if offset > PAGE_SIZE as usize - 4 || ptr.is_null() {
            return None;
        }
        let page = unsafe { std::slice::from_raw_parts(ptr, PAGE_SIZE as usize) };
        Some(u32::from_le_bytes([page[offset], page[offset + 1], page[offset + 2], page[offset + 3]]))
    }

    pub fn peek32(&mut self, addr: VAddr) -> u32 {
        let mut buf = [0u8; 4];
        self.read_bytes(addr, &mut buf);
        u32::from_le_bytes(buf)
    }

    fn note_fault(&mut self, addr: VAddr) {
        self.faulted += 1;
        let page = addr & !PAGE_MASK;
        let count = self.faults.entry(page).or_insert(0);
        *count += 1;
        if *count == 1 {
            log::warn!("access to unmapped guest address 0x{addr:08X}");
        }
    }

    pub fn fault_summary(&self) -> Vec<(VAddr, u32)> {
        self.faults.iter().map(|(&a, &c)| (a, c)).collect()
    }
}

fn add_guard(guards: &mut BTreeMap<VAddr, VAddr>, table: &mut [*mut u8], vaddr: VAddr, len: u32) {
    let (mut start, mut end) = (vaddr, vaddr.saturating_add(len));
    if start >= end {
        return;
    }
    let joined: Vec<(VAddr, VAddr)> =
        guards.range(..end).rev().take_while(|(_, &to)| to > start).map(|(&from, &to)| (from, to)).collect();
    for (from, to) in joined {
        guards.remove(&from);
        (start, end) = (start.min(from), end.max(to));
    }
    guards.insert(start, end);
    let pages = (vaddr >> PAGE_BITS) as usize..=((vaddr.saturating_add(len - 1)) >> PAGE_BITS) as usize;
    table[pages].fill(std::ptr::null_mut());
}

fn physical_pages(paddr: u32, len: u32) -> std::ops::RangeInclusive<u32> {
    (paddr >> PAGE_BITS)..=(paddr.saturating_add(len.max(1) - 1) >> PAGE_BITS)
}

fn aliases(mappings: &BTreeMap<VAddr, Mapping>, page: u32) -> impl Iterator<Item = VAddr> + '_ {
    let paddr = page << PAGE_BITS;
    mappings
        .values()
        .filter(move |mapping| paddr.wrapping_sub(mapping.paddr) < mapping.size)
        .map(move |mapping| mapping.base + (paddr - mapping.paddr))
}

fn guarded_page(guards: &BTreeMap<VAddr, VAddr>, index: usize) -> bool {
    let start = (index as u32) << PAGE_BITS;
    let end = start.wrapping_add(PAGE_SIZE);
    guards.range(..end).next_back().is_some_and(|(_, &to)| to > start)
}

fn take_guards(guards: &mut BTreeMap<VAddr, VAddr>, addr: VAddr, len: u32) -> Vec<(VAddr, VAddr)> {
    let end = addr.saturating_add(len.max(1));
    let hit: Vec<(VAddr, VAddr)> =
        guards.range(..end).rev().take_while(|(_, &to)| to > addr).map(|(&from, &to)| (from, to)).collect();
    for (from, _) in &hit {
        guards.remove(from);
    }
    hit
}

impl Bus for Memory {
    #[inline(always)]
    fn read8(&mut self, addr: u32) -> u8 {
        match self.cpu_page_read(addr, 1) {
            Some(page) => page[(addr & PAGE_MASK) as usize],
            None => {
                self.note_fault(addr);
                0
            }
        }
    }

    #[inline(always)]
    fn read16(&mut self, addr: u32) -> u16 {
        let offset = (addr & PAGE_MASK) as usize;
        if offset <= PAGE_SIZE as usize - 2 {
            match self.cpu_page_read(addr, 2) {
                Some(page) => u16::from_le_bytes([page[offset], page[offset + 1]]),
                None => {
                    self.note_fault(addr);
                    0
                }
            }
        } else {
            self.unguard(addr, 2);
            let mut buf = [0u8; 2];
            self.read_bytes(addr, &mut buf);
            u16::from_le_bytes(buf)
        }
    }

    #[inline(always)]
    fn read32(&mut self, addr: u32) -> u32 {
        let offset = (addr & PAGE_MASK) as usize;
        if offset <= PAGE_SIZE as usize - 4 {
            match self.cpu_page_read(addr, 4) {
                Some(page) => u32::from_le_bytes([
                    page[offset],
                    page[offset + 1],
                    page[offset + 2],
                    page[offset + 3],
                ]),
                None => {
                    self.note_fault(addr);
                    0
                }
            }
        } else {
            self.unguard(addr, 4);
            let mut buf = [0u8; 4];
            self.read_bytes(addr, &mut buf);
            u32::from_le_bytes(buf)
        }
    }

    #[inline(always)]
    fn write8(&mut self, addr: u32, value: u8) {
        if self.write_log.is_some() {
            self.note_write(addr, 1);
        }
        match self.cpu_page_write(addr, 1) {
            Some(page) => page[(addr & PAGE_MASK) as usize] = value,
            None => self.note_fault(addr),
        }
    }

    #[inline(always)]
    fn write16(&mut self, addr: u32, value: u16) {
        if self.write_log.is_some() {
            self.note_write(addr, 2);
        }
        let offset = (addr & PAGE_MASK) as usize;
        if offset <= PAGE_SIZE as usize - 2 {
            match self.cpu_page_write(addr, 2) {
                Some(page) => page[offset..offset + 2].copy_from_slice(&value.to_le_bytes()),
                None => self.note_fault(addr),
            }
        } else {
            self.unguard_writes(addr, 2);
            self.write_bytes(addr, &value.to_le_bytes());
        }
    }

    #[inline(always)]
    fn write32(&mut self, addr: u32, value: u32) {
        if self.write_log.is_some() {
            self.note_write(addr, 4);
        }
        let offset = (addr & PAGE_MASK) as usize;
        if offset <= PAGE_SIZE as usize - 4 {
            match self.cpu_page_write(addr, 4) {
                Some(page) => page[offset..offset + 4].copy_from_slice(&value.to_le_bytes()),
                None => self.note_fault(addr),
            }
        } else {
            self.unguard_writes(addr, 4);
            self.write_bytes(addr, &value.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mapped_page_is_in_the_map_and_noted() {
        let mut memory = Memory::new(false, 64 << 20);
        let block = memory.phys.allocate(MemoryRegion::Application, 0x4000).unwrap();
        for vaddr in [0x0010_0000, 0x081F_F000, 0x1F00_0000, 0xFFFF_C000] {
            memory.map(vaddr, block.addr, 0x4000, Permission::RW, MemoryState::Private);
        }
        memory.unmap(0x1F00_1000, 0x1000);
        let all: Vec<u32> = (0..PAGE_TABLE_ENTRIES).filter(|&page| !memory.read_table[page].is_null()).map(|page| page as u32).collect();
        assert_eq!(all.len(), 15);
        let written = memory.write_map(Vec::new()).unwrap();
        let map: MapState = postcard::from_bytes(&written).unwrap();
        assert_eq!(map.pages.iter().map(|page| page.0).collect::<Vec<_>>(), all);
        assert_eq!(postcard::to_allocvec(&map).unwrap(), written, "as serde writes it");
        memory.next_undo();
        assert!(memory.cpu_write_table.iter().all(|pointer| pointer.is_null()));
    }

    #[test]
    fn speculation_restores_aliases_physical_writes_and_mapping() {
        let mut memory = Memory::new(false, 0x4000);
        let block = memory.phys.allocate(MemoryRegion::Application, 0x2000).unwrap();
        memory.map(0x10000, block.addr, 0x2000, Permission::RW, MemoryState::Private);
        memory.map(0x20000, block.addr, 0x1000, Permission::RW, MemoryState::Alias);
        memory.write32(0x10000, 0x12345678);
        memory.begin_speculation();
        assert!(memory.write32_privileged(0x10000, 0xabcdef01));
        memory.write32(0x20000, 0x12345678);
        memory.write32(0x20000, 0xabcdef01);
        memory.phys.host_slice_mut(block.addr + 0x1000, 1).unwrap()[0] = 42;
        memory.unmap(0x10000, 0x2000);
        memory.rollback_speculation();
        assert_eq!(memory.read32(0x10000), 0x12345678);
        assert_eq!(memory.read8(0x11000), 0);
        assert_eq!(memory.read32(0x20000), 0x12345678);
        memory.begin_speculation();
        memory.write8(0x10000, 9);
        memory.commit_speculation();
        assert_eq!(memory.read8(0x20000), 9);
    }

    struct Drawn {
        asked: u32,
    }

    unsafe fn write_back(gpu: *mut (), _linear_base: u32, memory: &mut Memory, addr: VAddr, len: u32) {
        let drawn = unsafe { &mut *(gpu as *mut Drawn) };
        drawn.asked += 1;
        memory.write_bytes(addr, &vec![0xAB; len as usize]);
    }

    #[test]
    fn the_cpu_reads_what_the_gpu_drew() {
        let mut memory = Memory::new(false, 0x0400_0000);
        let block = memory.phys.allocate(MemoryRegion::Application, 0x3000).unwrap();
        memory.map(0x1F00_0000, block.addr, 0x3000, Permission::RW, MemoryState::Private);
        memory.guard_cpu_reads(0x1F00_1000, 0x2000);
        assert_eq!(memory.read32(0x1F00_1000), 0);

        let mut drawn = Drawn { asked: 0 };
        let gpu = &mut drawn as *mut Drawn as *mut ();
        unsafe { memory.set_gpu_sync(GpuSync { gpu, linear_base: 0, sync: write_back, sync_write: write_back }) };
        let mut bytes = [0u8; 4];
        memory.read_bytes(0x1F00_1000, &mut bytes);
        assert_eq!(bytes, [0; 4]);
        assert_eq!(memory.read32(0x1F00_0000), 0);
        assert_eq!(drawn.asked, 0);

        assert_eq!(memory.read32(0x1F00_2004), 0xABAB_ABAB);
        assert_eq!(memory.read8(0x1F00_1000), 0xAB);
        assert_eq!(drawn.asked, 1);
        memory.guard_cpu_reads(0x1F00_1000, 4);
        assert_eq!(memory.read16(0x1F00_1002), 0xABAB);
        assert_eq!(drawn.asked, 2);
        memory.write32(0x1F00_2000, 0x1234_5678);
        memory.guard_cpu_reads(0x1F00_2800, 0x100);
        assert_eq!(memory.read32(0x1F00_2000), 0x1234_5678);
        assert_eq!(drawn.asked, 2);
        assert_eq!(memory.read32(0x1F00_28FC), 0xABAB_ABAB);
        assert_eq!(drawn.asked, 3);
        memory.guard_cpu_reads(0x1F00_2808, 0x10);
        assert_eq!(memory.read32(0x1F00_2806), 0xABAB_ABAB);
        assert_eq!(drawn.asked, 4);
        memory.guard_cpu_reads(0x1F00_1000, 0x800);
        memory.guard_cpu_reads(0x1F00_1800, 0x800);
        memory.read32(0x1F00_1C00);
        assert_eq!(drawn.asked, 5);
        assert_eq!(memory.guards.len(), 1);
        memory.map(0x1F00_1000, block.addr + 0x1000, 0x1000, Permission::RW, MemoryState::Private);
        memory.read32(0x1F00_1000);
        assert_eq!(drawn.asked, 6);
        memory.clear_gpu_sync();
    }

    #[test]
    fn the_cpu_writes_over_what_the_gpu_drew() {
        let mut memory = Memory::new(false, 0x0400_0000);
        let block = memory.phys.allocate(MemoryRegion::Application, 0x3000).unwrap();
        memory.map(0x1F00_0000, block.addr, 0x3000, Permission::RW, MemoryState::Private);
        memory.guard_cpu_writes(0x1F00_1000, 0x2000);

        let mut drawn = Drawn { asked: 0 };
        let gpu = &mut drawn as *mut Drawn as *mut ();
        unsafe { memory.set_gpu_sync(GpuSync { gpu, linear_base: 0, sync: write_back, sync_write: write_back }) };
        assert_eq!(memory.read32(0x1F00_1000), 0);
        memory.write32(0x1F00_0FFC, 1);
        assert_eq!(drawn.asked, 0);

        memory.write8(0x1F00_1004, 0x12);
        assert_eq!(drawn.asked, 1);
        assert_eq!(memory.read32(0x1F00_1004), 0xABAB_AB12);
        memory.write16(0x1F00_2FFE, 0x3456);
        assert_eq!(drawn.asked, 1);
        assert_eq!(memory.read32(0x1F00_2FFC), 0x3456_ABAB);
        memory.guard_cpu_writes(0x1F00_1000, 0x10);
        memory.write32(0x1F00_0FFE, 0x7788_9900);
        assert_eq!(drawn.asked, 2);
        assert_eq!(memory.read32(0x1F00_1000), 0xABAB_7788);
        memory.guard_cpu_writes(0x1F00_2000, 4);
        memory.map(0x1F00_2000, block.addr + 0x2000, 0x1000, Permission::RW, MemoryState::Private);
        memory.write8(0x1F00_2000, 0);
        assert_eq!(drawn.asked, 3);
        assert_eq!(memory.read32(0x1F00_2000), 0xABAB_AB00);
        memory.clear_gpu_sync();
    }

    #[test]
    fn a_watch_ends_at_any_write_over_it() {
        let mut memory = Memory::new(false, 0x0400_0000);
        let block = memory.phys.allocate(MemoryRegion::Application, 0x3000).unwrap();
        memory.map(0x1400_0000, block.addr, 0x3000, Permission::RW, MemoryState::Private);
        memory.map(0x0800_0000, block.addr, 0x3000, Permission::RW, MemoryState::Alias);
        let texture = (block.addr + 0x1000, 0x1000);
        let writes: [(&str, fn(&mut Memory, u32)); 6] = [
            ("the CPU", |memory, _| memory.write32(0x1400_1010, 1)),
            ("the CPU through an alias", |memory, _| memory.write8(0x0800_1FFF, 1)),
            ("a service", |memory, _| memory.write_bytes(0x1400_0FFE, &[1, 2, 3])),
            ("physical memory", |memory, paddr| _ = memory.write_physical(paddr + 0x1800, &[1])),
            ("zeroing", |memory, paddr| _ = memory.zero_physical(paddr + 0x1000, 4)),
            ("the CPU through a later mapping", |memory, _| {
                memory.mirror(0x0900_0000, 0x1400_0000, 0x3000);
                memory.write16(0x0900_1002, 1);
            }),
        ];
        for (what, write) in writes {
            let watch = memory.watch_physical(texture.0, texture.1);
            memory.write32(0x1400_0000, 1);
            memory.write32(0x1400_2000, 1);
            assert!(memory.unchanged_physical(texture.0, texture.1, watch), "{what}: a write beside it");
            write(&mut memory, block.addr);
            assert!(!memory.unchanged_physical(texture.0, texture.1, watch), "{what}");
            assert!(!memory.cpu_write_table[0x14001].is_null(), "{what}: the CPU writes the page fast again");
        }
    }
}
