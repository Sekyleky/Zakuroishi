use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;

use recomp_abi::live::WayIn;
use recomp_abi::{Context, EXIT_UNWIND};
use zakuro_common::memory_map::PAGE_SIZE;

use crate::cheats::Space;
use crate::memory::Memory;
use crate::recompiled::Library;
use crate::System;

unsafe extern "C" fn taken_out(ctx: *mut Context) {
    unsafe { (*ctx).exit = EXIT_UNWIND };
}

#[derive(Default)]
pub(crate) struct Taken {
    homes: BTreeSet<u32>,
    pub(crate) codes: HashSet<usize>,
    was: BTreeMap<usize, Vec<u8>>,
}

impl Taken {
    pub(crate) fn set(&mut self, library: &recomp_abi::Library, homes: BTreeSet<u32>) -> Result<(), String> {
        if homes == self.homes {
            return Ok(());
        }
        let mut writes = BTreeMap::new();
        let (mut codes, mut was) = (HashSet::new(), BTreeMap::new());
        for way in homes.iter().flat_map(|&home| library.ways_in(home)) {
            let (at, jump) = match way {
                WayIn::Code(at) => {
                    codes.insert(at);
                    (at, jump(taken_out as *const () as usize)?)
                }
                WayIn::Inner { out: 0, .. } => return Err("the library has no way out of its translated functions".into()),
                WayIn::Inner { at, address, out } => (at, jump_inner(out, address)?),
            };
            let now = unsafe { std::slice::from_raw_parts(at as *const u8, jump.len()) };
            let old = self.was.get(&at).cloned().unwrap_or_else(|| now.to_vec());
            if now != jump {
                writes.insert(at, jump);
            }
            was.insert(at, old);
        }
        writes.extend(self.was.iter().filter(|(at, _)| !was.contains_key(at)).map(|(&at, old)| (at, old.clone())));
        let written = unsafe { write_code(&writes) };
        let before = std::mem::replace(self, Taken { homes, codes, was });
        if written.is_err() {
            self.homes.extend(before.homes);
            self.codes.extend(before.codes);
            self.was.extend(before.was);
        }
        written
    }

    pub(crate) fn homes(&self) -> &BTreeSet<u32> {
        &self.homes
    }
}

fn jump(to: usize) -> Result<Vec<u8>, String> {
    let mut code = if cfg!(target_arch = "aarch64") {
        [0x5800_0050u32, 0xD61F_0200].map(u32::to_le_bytes).concat()
    } else if cfg!(target_arch = "x86_64") {
        vec![0xFF, 0x25, 0, 0, 0, 0]
    } else {
        return Err("not on this processor".into());
    };
    code.extend(to.to_le_bytes());
    Ok(code)
}

fn jump_inner(to: usize, address: u32) -> Result<Vec<u8>, String> {
    if !cfg!(target_arch = "aarch64") {
        return Err("not on this processor".into());
    }
    let mut code = [0x1800_0076u32, 0x5800_0070, 0xD61F_0200, address].map(u32::to_le_bytes).concat();
    code.extend(to.to_le_bytes());
    Ok(code)
}

#[cfg(unix)]
unsafe fn write_code(writes: &BTreeMap<usize, Vec<u8>>) -> Result<(), String> {
    use std::io::Error;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let mut pages: BTreeMap<usize, *mut u8> = BTreeMap::new();
    for (&at, bytes) in writes {
        for place in (at / page..=(at + bytes.len() - 1) / page).map(|index| index * page) {
            pages.insert(place, std::ptr::null_mut());
        }
    }
    let drop_copies = |pages: &BTreeMap<usize, *mut u8>| {
        for copy in pages.values().filter(|copy| !copy.is_null()) {
            unsafe { libc::munmap(copy.cast(), page) };
        }
    };
    for place in pages.keys().copied().collect::<Vec<_>>() {
        let copy = unsafe { libc::mmap(std::ptr::null_mut(), page, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
        if copy == libc::MAP_FAILED {
            drop_copies(&pages);
            return Err(format!("no memory for the changed code, {}", Error::last_os_error()));
        }
        pages.insert(place, copy.cast());
        let bytes = unsafe {
            std::ptr::copy_nonoverlapping(place as *const u8, copy.cast(), page);
            std::slice::from_raw_parts_mut(copy.cast::<u8>(), page)
        };
        for (&at, new) in writes.range(..place + page) {
            let (from, to) = (at.max(place), (at + new.len()).min(place + page));
            if from < to {
                bytes[from - place..to - place].copy_from_slice(&new[from - at..to - at]);
            }
        }
        if unsafe { libc::mprotect(copy, page, libc::PROT_READ | libc::PROT_EXEC) } != 0 {
            let error = Error::last_os_error();
            drop_copies(&pages);
            return Err(format!("the system runs no code made here, {error}"));
        }
    }
    for (&place, copy) in &mut pages {
        if unsafe { move_page(*copy, place, page) } {
            *copy = std::ptr::null_mut();
            unsafe { sync_code(place, page) };
        } else {
            let error = Error::last_os_error();
            drop_copies(&pages);
            return Err(format!("the changed code could not go in place, {error}"));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
unsafe fn write_code(_writes: &BTreeMap<usize, Vec<u8>>) -> Result<(), String> {
    Err("not on this system".into())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn move_page(copy: *mut u8, place: usize, page: usize) -> bool {
    unsafe { libc::syscall(libc::SYS_mremap, copy, page, page, 1 | 2, place) != -1 }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
unsafe fn move_page(_copy: *mut u8, _place: usize, _page: usize) -> bool {
    false
}

#[cfg(target_arch = "aarch64")]
unsafe fn sync_code(place: usize, size: usize) {
    use std::arch::asm;
    unsafe {
        let ctr: u64;
        asm!("mrs {}, ctr_el0", out(reg) ctr);
        let (data, code) = (4usize << (ctr >> 16 & 15), 4usize << (ctr & 15));
        for line in (place..place + size).step_by(data) {
            asm!("dc cvau, {}", in(reg) line);
        }
        asm!("dsb ish");
        for line in (place..place + size).step_by(code) {
            asm!("ic ivau, {}", in(reg) line);
        }
        asm!("dsb ish", "isb");
    }
}

#[cfg(not(target_arch = "aarch64"))]
unsafe fn sync_code(_place: usize, _size: usize) {}

fn differences(was: &[u8], now: &[u8], base: u32) -> Vec<Range<u32>> {
    let mut found: Vec<Range<u32>> = Vec::new();
    for (index, _) in was.iter().zip(now).enumerate().filter(|(_, (was, now))| was != now) {
        let at = base + index as u32;
        match found.last_mut() {
            Some(range) if range.end == at => range.end += 1,
            _ => found.push(at..at + 1),
        }
    }
    found
}

impl System {
    pub fn code_changes(&self) -> bool {
        self.recompiled.as_ref().is_none_or(|library| library.knows_code())
    }

    pub fn change_code(&mut self, starting: bool, change: impl FnOnce(&mut [u8])) -> Result<usize, String> {
        let title = self.title.as_ref().ok_or("no game runs")?;
        let mut built = title.code().map_err(|error| error.to_string())?;
        let mut now = built.clone();
        change(&mut now);
        let segments = crate::loader::segments(&title.exheader);
        let mut out = 0;
        if let Some(library) = &self.recompiled {
            if let Some((_, patch)) = library.code_mods() {
                let _ = crate::mods::apply_ips(&mut built, patch);
            }
            let text = &title.exheader.text;
            let size = (text.num_pages * PAGE_SIZE) as usize;
            let changed = differences(&built[..size.min(built.len())], &now[..size.min(now.len())], text.address);
            out = library.take_out(&changed, false)?;
        }
        drop(built);
        let mut old = vec![0; PAGE_SIZE as usize];
        for segment in &segments {
            let (name, address, mut place) = (segment.name, segment.info.address, segment.bytes(now.len()));
            if name == ".data" && !starting {
                continue;
            }
            if name == ".data" && title.laid_out() {
                place.end = now.len();
            }
            let Some(bytes) = now.get(place) else { continue };
            for (index, page) in bytes.chunks(old.len()).enumerate() {
                let at = address + (index * old.len()) as u32;
                self.memory.read_bytes_quiet(at, &mut old[..page.len()]);
                if old[..page.len()] != *page {
                    self.memory.poke_bytes(at, page);
                }
            }
        }
        Ok(out)
    }

    pub fn cheat_space(&mut self) -> impl Space + '_ {
        let text = self.title.as_ref().map_or(0..0, |title| title.exheader.text.address..title.exheader.text.address + title.exheader.text.num_pages * PAGE_SIZE);
        CheatSpace { library: self.recompiled.as_deref().filter(|library| library.knows_code()), memory: &mut self.memory, text }
    }
}

struct CheatSpace<'a> {
    memory: &'a mut Memory,
    library: Option<&'a Library>,
    text: Range<u32>,
}

impl Space for CheatSpace<'_> {
    fn read(&mut self, addr: u32, out: &mut [u8]) {
        self.memory.read(addr, out);
    }

    fn write(&mut self, addr: u32, data: &[u8]) {
        let end = addr.saturating_add(data.len() as u32);
        if addr < self.text.end && self.text.start < end {
            let mut now = vec![0; data.len()];
            self.memory.read(addr, &mut now);
            if now == data {
                return;
            }
            if let Some(Err(error)) = self.library.map(|library| library.take_out(std::slice::from_ref(&(addr..end)), true)) {
                log::warn!("a cheat's change to the code at {addr:08X} has no effect, {error}");
            }
        }
        self.memory.write(addr, data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differences_join_what_is_side_by_side() {
        let mut now = vec![0u8; 16];
        (now[2], now[3], now[9]) = (1, 1, 1);
        assert_eq!(differences(&[0; 16], &now, 0x10_0000), [0x10_0002..0x10_0004, 0x10_0009..0x10_000A]);
        assert!(differences(&now, &now, 0).is_empty());
    }
}
