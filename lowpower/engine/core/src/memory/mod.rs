pub mod config;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod fastmem;
pub mod physical;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use zakuro_common::memory_map::*;
use zakuro_common::VAddr;
use zakuro_cpu::Bus;

pub use physical::{MemoryRegion, PhysicalBlock, PhysicalMemory};

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Mapping {
    pub base: VAddr,
    pub size: u32,
    pub paddr: u32,
    #[serde(with = "zakuro_common::serial::flags")]
    pub permission: Permission,
    pub state: MemoryState,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Layout {
    mappings: Vec<Mapping>,
    pages: Vec<(u32, u32, Option<u32>, Option<u32>)>,
    linear_base: VAddr,
    allocated: Vec<(u32, u32)>,
    regions: [(u32, u32); 3],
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

    mappings: BTreeMap<VAddr, Mapping>,

    faults: BTreeMap<VAddr, u32>,
    pub new_fault: Option<VAddr>,

    #[cfg(any(target_os = "linux", target_os = "android"))]
    view: Option<fastmem::View>,

    pub linear_base: VAddr,
}

// SAFETY: page table pointers point into allocations phys owns and never reallocates
unsafe impl Send for Memory {}

impl Memory {
    pub fn new(new3ds: bool, app_bytes: u32) -> Memory {
        Memory {
            phys: PhysicalMemory::new(new3ds, app_bytes),
            read_table: vec![std::ptr::null_mut(); PAGE_TABLE_ENTRIES],
            write_table: vec![std::ptr::null_mut(); PAGE_TABLE_ENTRIES],
            mappings: BTreeMap::new(),
            faults: BTreeMap::new(),
            new_fault: None,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            view: fastmem::View::new(),
            linear_base: 0,
        }
    }

    pub fn with_linear_base(mut self, linear_base: VAddr) -> Memory {
        self.linear_base = linear_base;
        self
    }

    fn gpu_reads(&self, vaddr: VAddr) -> bool {
        vaddr.wrapping_sub(self.linear_base) < FCRAM_SIZE_NEW3DS || (VRAM_VADDR..VRAM_VADDR + VRAM_SIZE).contains(&vaddr)
    }

    fn note_physical(&self, paddr: u32, len: u32) {
        if paddr >= FCRAM_PADDR {
            zakuro_gpu::journal::note(self.linear_base.wrapping_add(paddr - FCRAM_PADDR), len);
        } else if (VRAM_PADDR..VRAM_PADDR + VRAM_SIZE).contains(&paddr) {
            zakuro_gpu::journal::note(VRAM_VADDR + (paddr - VRAM_PADDR), len);
        }
    }

    pub fn fastmem(&self) -> *mut u8 {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let (Some(view), true) = (&self.view, self.phys.backing(FCRAM_PADDR, PAGE_SIZE).is_some()) {
            return view.base();
        }
        std::ptr::null_mut()
    }

    pub fn map(
        &mut self,
        vaddr: VAddr,
        paddr: u32,
        size: u32,
        permission: Permission,
        state: MemoryState,
    ) {
        let vaddr = vaddr & !PAGE_MASK;
        let size = (size + PAGE_MASK) & !PAGE_MASK;

        for page in 0..size / PAGE_SIZE {
            let page_vaddr = vaddr + page * PAGE_SIZE;
            let page_paddr = paddr + page * PAGE_SIZE;
            let Some(host) = self.phys.host_slice_mut(page_paddr, PAGE_SIZE) else {
                log::error!("map: no physical memory at 0x{page_paddr:08X}");
                continue;
            };
            let ptr = host.as_mut_ptr();
            let index = (page_vaddr >> PAGE_BITS) as usize;
            if permission.contains(Permission::READ) {
                self.read_table[index] = ptr;
            }
            if permission.contains(Permission::WRITE) {
                self.write_table[index] = ptr;
            }
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(view) = &self.view {
            match self.phys.backing(paddr, size) {
                Some((fd, offset)) => {
                    if !view.map(vaddr, size, fd, offset) {
                        log::error!("map: the fastmem view could not map 0x{vaddr:08X}");
                    }
                }
                None => view.unmap(vaddr, size),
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

    pub fn protect(&mut self, vaddr: VAddr, size: u32, permission: Permission) -> bool {
        let pages = (vaddr >> PAGE_BITS) as usize..(vaddr as usize + size as usize).div_ceil(PAGE_SIZE as usize);
        if pages.end > self.read_table.len() || pages.clone().any(|page| self.read_table[page].is_null()) {
            return false;
        }
        for page in pages {
            self.write_table[page] = if permission.contains(Permission::WRITE) { self.read_table[page] } else { std::ptr::null_mut() };
        }
        true
    }

    pub fn unmap(&mut self, vaddr: VAddr, size: u32) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(view) = &self.view {
            view.unmap(vaddr, size);
        }
        for page in 0..size / PAGE_SIZE {
            let index = ((vaddr + page * PAGE_SIZE) >> PAGE_BITS) as usize;
            self.read_table[index] = std::ptr::null_mut();
            self.write_table[index] = std::ptr::null_mut();
        }
        self.mappings.retain(|_, m| {
            !(m.base >= vaddr && m.base + m.size <= vaddr.wrapping_add(size))
        });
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

    pub fn read_bytes(&mut self, vaddr: VAddr, out: &mut [u8]) {
        if !self.read_bytes_quiet(vaddr, out) {
            self.note_fault(vaddr);
        }
    }

    pub fn read_bytes_quiet(&self, vaddr: VAddr, out: &mut [u8]) -> bool {
        let mut mapped = true;
        let mut done = 0usize;
        while done < out.len() {
            let addr = vaddr.wrapping_add(done as u32);
            let offset = (addr & PAGE_MASK) as usize;
            let chunk = (PAGE_SIZE as usize - offset).min(out.len() - done);
            match self.page_read(addr) {
                Some(page) => out[done..done + chunk]
                    .copy_from_slice(&page[offset..offset + chunk]),
                None => {
                    mapped = false;
                    out[done..done + chunk].fill(0);
                }
            }
            done += chunk;
        }
        mapped
    }

    pub fn write_bytes(&mut self, vaddr: VAddr, data: &[u8]) {
        if !self.write_bytes_quiet(vaddr, data) {
            self.note_fault(vaddr);
        }
    }

    pub fn write_bytes_quiet(&mut self, vaddr: VAddr, data: &[u8]) -> bool {
        self.write_bytes_to(vaddr, data, false)
    }

    pub fn poke_bytes(&mut self, vaddr: VAddr, data: &[u8]) -> bool {
        self.write_bytes_to(vaddr, data, true)
    }

    fn write_bytes_to(&mut self, vaddr: VAddr, data: &[u8], read_only: bool) -> bool {
        if self.gpu_reads(vaddr) {
            zakuro_gpu::journal::note(vaddr, data.len() as u32);
        }
        let mut mapped = true;
        let mut done = 0usize;
        while done < data.len() {
            let addr = vaddr.wrapping_add(done as u32);
            let offset = (addr & PAGE_MASK) as usize;
            let chunk = (PAGE_SIZE as usize - offset).min(data.len() - done);
            let page = match self.page_write(addr) {
                None if read_only => self.page_poke(addr),
                page => page,
            };
            match page {
                Some(page) => page[offset..offset + chunk]
                    .copy_from_slice(&data[done..done + chunk]),
                None => mapped = false,
            }
            done += chunk;
        }
        mapped
    }

    pub fn write_physical(&mut self, paddr: u32, data: &[u8]) -> bool {
        self.note_physical(paddr, data.len() as u32);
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
        match self.phys.host_slice_mut(paddr, out.len() as u32) {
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
        self.note_physical(paddr, size);
        let zeroed = self.phys.zero(paddr, size);
        if !zeroed {
            log::error!("zeroing unbacked physical address 0x{paddr:08X}");
        }
        zeroed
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
    fn page_read(&self, addr: VAddr) -> Option<&[u8]> {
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

    fn page_poke(&mut self, addr: VAddr) -> Option<&mut [u8]> {
        let ptr = self.read_table[(addr >> PAGE_BITS) as usize];
        if ptr.is_null() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts_mut(ptr, PAGE_SIZE as usize) })
    }

    pub(crate) fn layout(&self) -> Layout {
        let mut pages: Vec<(u32, u32, Option<u32>, Option<u32>)> = Vec::new();
        let paddr = |ptr: *mut u8| (!ptr.is_null()).then(|| self.phys.paddr_of(ptr)).flatten();
        for (index, (&read, &write)) in self.read_table.iter().zip(&self.write_table).enumerate() {
            let (read, write) = (paddr(read), paddr(write));
            if read.is_none() && write.is_none() {
                continue;
            }
            let next = |run: Option<u32>, count: u32| run.map(|paddr| paddr + count * PAGE_SIZE);
            match pages.last_mut() {
                Some((first, count, run_read, run_write)) if *first + *count == index as u32 && next(*run_read, *count) == read && next(*run_write, *count) == write => *count += 1,
                _ => pages.push((index as u32, 1, read, write)),
            }
        }
        let (allocated, regions) = self.phys.allocations();
        Layout { mappings: self.mappings.values().copied().collect(), pages, linear_base: self.linear_base, allocated, regions }
    }

    pub(crate) fn set_layout(&mut self, layout: Layout) -> Result<(), String> {
        if !self.phys.set_allocations(&layout.allocated, layout.regions) {
            return Err("the state's memory is laid out for another game".into());
        }
        self.mappings = layout.mappings.into_iter().map(|mapping| (mapping.base, mapping)).collect();
        self.read_table.fill(std::ptr::null_mut());
        self.write_table.fill(std::ptr::null_mut());
        self.new_fault = None;
        self.linear_base = layout.linear_base;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(view) = &self.view {
            view.unmap(0, u32::MAX);
        }
        for (first, count, read, write) in layout.pages {
            for page in 0..count {
                let index = (first + page) as usize;
                if index >= self.read_table.len() {
                    break;
                }
                let mut host = |paddr: Option<u32>| paddr.and_then(|paddr| self.phys.host_slice_mut(paddr + page * PAGE_SIZE, PAGE_SIZE)).map_or(std::ptr::null_mut(), |slice| slice.as_mut_ptr());
                let (read, write) = (host(read), host(write));
                self.read_table[index] = read;
                self.write_table[index] = write;
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if let (Some(view), Some(paddr)) = (&self.view, read.or(write)) {
                let pieces = match self.phys.backing(paddr, count * PAGE_SIZE) {
                    Some(_) => vec![(0, count)],
                    None => (0..count).map(|page| (page, 1)).collect(),
                };
                for (page, pages) in pieces {
                    let (vaddr, paddr) = ((first + page) << PAGE_BITS, paddr + page * PAGE_SIZE);
                    if let Some((fd, offset)) = self.phys.backing(paddr, pages * PAGE_SIZE) {
                        if !view.map(vaddr, pages * PAGE_SIZE, fd, offset) {
                            log::error!("the fastmem view could not map 0x{vaddr:08X} again");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn page_tables(&self) -> (*const *mut u8, *const *mut u8) {
        (self.read_table.as_ptr(), self.write_table.as_ptr())
    }

    fn note_fault(&mut self, addr: VAddr) {
        let page = addr & !PAGE_MASK;
        let count = self.faults.entry(page).or_insert(0);
        *count += 1;
        if *count == 1 {
            self.new_fault = Some(addr);
        }
    }

    pub fn fault_summary(&self) -> Vec<(VAddr, u32)> {
        self.faults.iter().map(|(&a, &c)| (a, c)).collect()
    }
}

impl Bus for Memory {
    fn store_exclusive(&mut self, addr: u32, size: u32, expected: u64, value: u64) -> bool {
        use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering::SeqCst};
        let base = self.fastmem();
        if !crate::dual::any_active() || base.is_null() || addr % [4, 8, 1, 2][size as usize & 3] != 0 {
            return zakuro_cpu::store_exclusive_plain(self, addr, size, expected, value);
        }
        unsafe {
            let at = base.add(addr as usize);
            match size {
                0 => AtomicU32::from_ptr(at as *mut u32).compare_exchange(expected as u32, value as u32, SeqCst, SeqCst).is_ok(),
                1 => AtomicU64::from_ptr(at as *mut u64).compare_exchange(expected, value, SeqCst, SeqCst).is_ok(),
                2 => AtomicU8::from_ptr(at).compare_exchange(expected as u8, value as u8, SeqCst, SeqCst).is_ok(),
                _ => AtomicU16::from_ptr(at as *mut u16).compare_exchange(expected as u16, value as u16, SeqCst, SeqCst).is_ok(),
            }
        }
    }

    #[inline(always)]
    fn read8(&mut self, addr: u32) -> u8 {
        match self.page_read(addr) {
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
            match self.page_read(addr) {
                Some(page) => u16::from_le_bytes([page[offset], page[offset + 1]]),
                None => {
                    self.note_fault(addr);
                    0
                }
            }
        } else {
            let mut buf = [0u8; 2];
            self.read_bytes(addr, &mut buf);
            u16::from_le_bytes(buf)
        }
    }

    #[inline(always)]
    fn read32(&mut self, addr: u32) -> u32 {
        let offset = (addr & PAGE_MASK) as usize;
        if offset <= PAGE_SIZE as usize - 4 {
            match self.page_read(addr) {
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
            let mut buf = [0u8; 4];
            self.read_bytes(addr, &mut buf);
            u32::from_le_bytes(buf)
        }
    }

    #[inline(always)]
    fn write8(&mut self, addr: u32, value: u8) {
        match self.page_write(addr) {
            Some(page) => page[(addr & PAGE_MASK) as usize] = value,
            None => self.note_fault(addr),
        }
    }

    #[inline(always)]
    fn write16(&mut self, addr: u32, value: u16) {
        let offset = (addr & PAGE_MASK) as usize;
        if offset <= PAGE_SIZE as usize - 2 {
            match self.page_write(addr) {
                Some(page) => page[offset..offset + 2].copy_from_slice(&value.to_le_bytes()),
                None => self.note_fault(addr),
            }
        } else {
            self.write_bytes(addr, &value.to_le_bytes());
        }
    }

    #[inline(always)]
    fn write32(&mut self, addr: u32, value: u32) {
        let offset = (addr & PAGE_MASK) as usize;
        if offset <= PAGE_SIZE as usize - 4 {
            match self.page_write(addr) {
                Some(page) => page[offset..offset + 4].copy_from_slice(&value.to_le_bytes()),
                None => self.note_fault(addr),
            }
        } else {
            self.write_bytes(addr, &value.to_le_bytes());
        }
    }
}
