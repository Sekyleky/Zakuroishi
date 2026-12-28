use serde::{Deserialize, Serialize};

use zakuro_common::memory_map::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryRegion {
    Application,
    System,
    Base,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalBlock {
    pub addr: u32,
    pub size: u32,
}

pub struct Store {
    ptr: *mut u8,
    len: usize,
    offset: Option<u64>,
}

impl std::ops::Deref for Store {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: ptr and len came from one allocation or mapping that lives as long as the PhysicalMemory owning this
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl std::ops::DerefMut for Store {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

struct Shared {
    fd: i32,
    base: *mut u8,
    len: usize,
}

impl Shared {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn new(len: usize) -> Option<Shared> {
        unsafe {
            let fd = libc::memfd_create(c"zakuro-physical".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return None;
            }
            if libc::ftruncate(fd, len as libc::off_t) != 0 {
                libc::close(fd);
                return None;
            }
            let base = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
            if base == libc::MAP_FAILED {
                libc::close(fd);
                return None;
            }
            Some(Shared { fd, base: base as *mut u8, len })
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn new(_len: usize) -> Option<Shared> {
        None
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        unsafe {
            libc::munmap(self.base as *mut libc::c_void, self.len);
            libc::close(self.fd);
        }
    }
}

pub struct PhysicalMemory {
    pub fcram: Store,
    pub vram: Store,
    pub dsp_ram: Store,
    pub axi_wram: Store,
    shared: Option<Shared>,
    _own: Vec<Box<[u8]>>,

    allocated: Vec<bool>,
    regions: [(u32, u32); 3],
}

impl PhysicalMemory {
    pub fn new(new3ds: bool, app_bytes: u32) -> PhysicalMemory {
        let total = fcram_size(new3ds);
        let app = app_bytes.min(total);
        let system = (total - app).min(32 * 1024 * 1024);
        let base = total - app - system;

        let pages = (total / PAGE_SIZE) as usize;
        let app_pages = app / PAGE_SIZE;
        let system_pages = system / PAGE_SIZE;
        let base_pages = base / PAGE_SIZE;

        let sizes = [total as usize, VRAM_SIZE as usize, DSP_RAM_SIZE as usize, AXI_WRAM_SIZE as usize];
        let shared = Shared::new(sizes.iter().sum());
        let mut own = Vec::new();
        let mut offset = 0;
        let [fcram, vram, dsp_ram, axi_wram] = sizes.map(|len| {
            let store = match &shared {
                Some(shared) => Store { ptr: unsafe { shared.base.add(offset) }, len, offset: Some(offset as u64) },
                None => {
                    let mut memory = vec![0u8; len].into_boxed_slice();
                    let ptr = memory.as_mut_ptr();
                    own.push(memory);
                    Store { ptr, len, offset: None }
                }
            };
            offset += len;
            store
        });

        PhysicalMemory {
            fcram,
            vram,
            dsp_ram,
            axi_wram,
            shared,
            _own: own,
            allocated: vec![false; pages],
            regions: [
                (0, app_pages),
                (app_pages, system_pages),
                (app_pages + system_pages, base_pages),
            ],
        }
    }

    pub fn config_mem_mut(&mut self) -> &mut [u8] {
        let offset = (CONFIG_MEM_VADDR - AXI_WRAM_PADDR) as usize;
        &mut self.axi_wram[offset..offset + CONFIG_MEM_SIZE as usize]
    }

    pub fn shared_page_mut(&mut self) -> &mut [u8] {
        let offset = (SHARED_PAGE_VADDR - AXI_WRAM_PADDR) as usize;
        &mut self.axi_wram[offset..offset + SHARED_PAGE_SIZE as usize]
    }

    fn region_pages(&self, region: MemoryRegion) -> (u32, u32) {
        self.regions[match region {
            MemoryRegion::Application => 0,
            MemoryRegion::System => 1,
            MemoryRegion::Base => 2,
        }]
    }

    pub fn region_size(&self, region: MemoryRegion) -> u32 {
        self.region_pages(region).1 * PAGE_SIZE
    }

    pub fn region_used(&self, region: MemoryRegion) -> u32 {
        let (start, count) = self.region_pages(region);
        let used = self.allocated[start as usize..(start + count) as usize]
            .iter()
            .filter(|&&a| a)
            .count();
        used as u32 * PAGE_SIZE
    }

    pub fn region_free(&self, region: MemoryRegion) -> u32 {
        self.region_size(region) - self.region_used(region)
    }

    pub fn allocate(&mut self, region: MemoryRegion, size: u32) -> Option<PhysicalBlock> {
        let needed = (align_up(size, PAGE_SIZE) / PAGE_SIZE) as usize;
        if needed == 0 {
            return Some(PhysicalBlock {
                addr: FCRAM_PADDR,
                size: 0,
            });
        }

        let (start, count) = self.region_pages(region);
        let (start, count) = (start as usize, count as usize);

        let mut run = 0usize;
        for i in start..start + count {
            if self.allocated[i] {
                run = 0;
                continue;
            }
            run += 1;
            if run == needed {
                let first = i + 1 - needed;
                for page in &mut self.allocated[first..first + needed] {
                    *page = true;
                }
                return Some(PhysicalBlock {
                    addr: FCRAM_PADDR + (first as u32 * PAGE_SIZE),
                    size: needed as u32 * PAGE_SIZE,
                });
            }
        }
        None
    }

    pub fn free(&mut self, block: PhysicalBlock) {
        let first = ((block.addr - FCRAM_PADDR) / PAGE_SIZE) as usize;
        let count = (block.size / PAGE_SIZE) as usize;
        let end = (first + count).min(self.allocated.len());
        for page in &mut self.allocated[first..end] {
            *page = false;
        }
    }

    pub fn host_slice_mut(&mut self, paddr: u32, size: u32) -> Option<&mut [u8]> {
        let (base, store): (u32, &mut Store) = match paddr {
            p if (VRAM_PADDR..VRAM_PADDR + VRAM_SIZE).contains(&p) => (VRAM_PADDR, &mut self.vram),
            p if (DSP_RAM_PADDR..DSP_RAM_PADDR + DSP_RAM_SIZE).contains(&p) => {
                (DSP_RAM_PADDR, &mut self.dsp_ram)
            }
            p if (AXI_WRAM_PADDR..AXI_WRAM_PADDR + AXI_WRAM_SIZE).contains(&p) => {
                (AXI_WRAM_PADDR, &mut self.axi_wram)
            }
            p if p >= FCRAM_PADDR => (FCRAM_PADDR, &mut self.fcram),
            _ => return None,
        };
        let offset = (paddr - base) as usize;
        let end = offset.checked_add(size as usize)?;
        store.get_mut(offset..end)
    }
    pub fn backing(&self, paddr: u32, size: u32) -> Option<(i32, u64)> {
        let shared = self.shared.as_ref()?;
        let (base, store) = match paddr {
            p if (VRAM_PADDR..VRAM_PADDR + VRAM_SIZE).contains(&p) => (VRAM_PADDR, &self.vram),
            p if (DSP_RAM_PADDR..DSP_RAM_PADDR + DSP_RAM_SIZE).contains(&p) => (DSP_RAM_PADDR, &self.dsp_ram),
            p if (AXI_WRAM_PADDR..AXI_WRAM_PADDR + AXI_WRAM_SIZE).contains(&p) => (AXI_WRAM_PADDR, &self.axi_wram),
            p if p >= FCRAM_PADDR => (FCRAM_PADDR, &self.fcram),
            _ => return None,
        };
        let offset = (paddr - base) as u64;
        let start = store.offset?;
        (offset + size as u64 <= store.len as u64).then_some((shared.fd, start + offset))
    }

    pub fn zero(&mut self, paddr: u32, size: u32) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some((fd, offset)) = self.backing(paddr, size) {
            const PAGE: u64 = 0x1000;
            let (start, end) = (offset.next_multiple_of(PAGE), (offset + size as u64) / PAGE * PAGE);
            if end > start && unsafe { libc::fallocate(fd, libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE, start as libc::off_t, (end - start) as libc::off_t) } == 0 {
                let (head, tail) = ((start - offset) as u32, (offset + size as u64 - end) as u32);
                return self.fill(paddr, head) && self.fill(paddr + size - tail, tail);
            }
        }
        self.fill(paddr, size)
    }

    fn fill(&mut self, paddr: u32, size: u32) -> bool {
        self.host_slice_mut(paddr, size).map(|slice| slice.fill(0)).is_some()
    }

    pub fn paddr_of(&self, ptr: *const u8) -> Option<u32> {
        [(FCRAM_PADDR, &self.fcram), (VRAM_PADDR, &self.vram), (DSP_RAM_PADDR, &self.dsp_ram), (AXI_WRAM_PADDR, &self.axi_wram)]
            .into_iter()
            .find_map(|(paddr, store)| (ptr as usize).checked_sub(store.ptr as usize).filter(|&offset| offset < store.len).map(|offset| paddr + offset as u32))
    }

    // save-state format: this order must not change
    pub fn stores(&mut self) -> [(u32, &mut Store); 4] {
        [(FCRAM_PADDR, &mut self.fcram), (VRAM_PADDR, &mut self.vram), (DSP_RAM_PADDR, &mut self.dsp_ram), (AXI_WRAM_PADDR, &mut self.axi_wram)]
    }

    pub(crate) fn allocations(&self) -> (Vec<(u32, u32)>, [(u32, u32); 3]) {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for (page, _) in self.allocated.iter().enumerate().filter(|(_, &allocated)| allocated) {
            match runs.last_mut() {
                Some((first, count)) if *first + *count == page as u32 => *count += 1,
                _ => runs.push((page as u32, 1)),
            }
        }
        (runs, self.regions)
    }

    pub(crate) fn set_allocations(&mut self, runs: &[(u32, u32)], regions: [(u32, u32); 3]) -> bool {
        if regions != self.regions || runs.iter().any(|&(first, count)| first as usize + count as usize > self.allocated.len()) {
            return false;
        }
        self.allocated.fill(false);
        for &(first, count) in runs {
            self.allocated[first as usize..(first + count) as usize].fill(true);
        }
        true
    }

}

#[inline]
const fn align_up(value: u32, align: u32) -> u32 {
    (value + align - 1) & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeroing_lets_whole_pages_go_and_fills_the_ends() {
        let mut phys = PhysicalMemory::new(false, 64 * 1024 * 1024);
        let base = FCRAM_PADDR + 0x10_0000;
        phys.host_slice_mut(base, 0x5000).unwrap().fill(0xAB);
        assert!(phys.zero(base + 0x0800, 0x3000));
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some((fd, offset)) = phys.backing(base, 0x5000) {
            let data = unsafe { libc::lseek(fd, (offset + 0x1000) as libc::off_t, libc::SEEK_DATA) };
            assert_eq!(data as u64, offset + 0x3000);
        }
        let after = phys.host_slice_mut(base, 0x5000).unwrap().to_vec();
        assert!(after[..0x800].iter().all(|&byte| byte == 0xAB));
        assert!(after[0x800..0x3800].iter().all(|&byte| byte == 0));
        assert!(after[0x3800..].iter().all(|&byte| byte == 0xAB));
    }

    #[test]
    fn allocates_contiguously_and_frees() {
        let mut phys = PhysicalMemory::new(false, 64 * 1024 * 1024);
        let a = phys.allocate(MemoryRegion::Application, 0x4000).unwrap();
        let b = phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        assert_eq!(a.addr, FCRAM_PADDR);
        assert_eq!(a.size, 0x4000);
        assert_eq!(b.addr, FCRAM_PADDR + 0x4000);

        assert_eq!(phys.region_used(MemoryRegion::Application), 0x5000);
        phys.free(a);
        assert_eq!(phys.region_used(MemoryRegion::Application), 0x1000);

        let c = phys.allocate(MemoryRegion::Application, 0x2000).unwrap();
        assert_eq!(c.addr, FCRAM_PADDR);
    }

    #[test]
    fn refuses_to_overcommit() {
        let mut phys = PhysicalMemory::new(false, 0x4000);
        assert!(phys.allocate(MemoryRegion::Application, 0x4000).is_some());
        assert!(phys.allocate(MemoryRegion::Application, 0x1000).is_none());
    }

    #[test]
    fn regions_do_not_overlap() {
        let phys = PhysicalMemory::new(false, 64 * 1024 * 1024);
        assert_eq!(phys.region_size(MemoryRegion::Application), 64 << 20);
        assert_eq!(phys.region_size(MemoryRegion::System), 32 << 20);
        assert_eq!(phys.region_size(MemoryRegion::Base), 32 << 20);
    }
}
