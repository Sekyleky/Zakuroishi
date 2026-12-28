use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

const SPAN: usize = (1 << 32) + 0x1000;
const SLOTS: usize = 64;

static VIEWS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
pub static FAULTS: AtomicUsize = AtomicUsize::new(0);
pub static FAULTED: [AtomicU32; 16] = [const { AtomicU32::new(0) }; 16];

static mut PREVIOUS: Option<libc::sigaction> = None;

pub struct View {
    base: *mut u8,
    slot: usize,
}

impl View {
    pub fn new() -> Option<View> {
        install();
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SPAN,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return None;
        }
        let base = base as *mut u8;
        let Some(slot) = VIEWS.iter().position(|view| view.compare_exchange(0, base as usize, Ordering::AcqRel, Ordering::Acquire).is_ok()) else {
            unsafe { libc::munmap(base as *mut libc::c_void, SPAN) };
            return None;
        };
        Some(View { base, slot })
    }

    pub fn base(&self) -> *mut u8 {
        self.base
    }

    pub fn map(&self, vaddr: u32, size: u32, fd: i32, offset: u64) -> bool {
        if vaddr as usize + size as usize > SPAN {
            return false;
        }
        let mapped = unsafe {
            libc::mmap(
                self.base.add(vaddr as usize) as *mut libc::c_void,
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                fd,
                offset as libc::off_t,
            )
        };
        mapped != libc::MAP_FAILED
    }

    pub fn unmap(&self, vaddr: u32, size: u32) {
        let size = (size as usize).min(SPAN - vaddr as usize);
        unsafe {
            libc::mmap(
                self.base.add(vaddr as usize) as *mut libc::c_void,
                size,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED | libc::MAP_NORESERVE,
                -1,
                0,
            );
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        VIEWS[self.slot].store(0, Ordering::Release);
        unsafe { libc::munmap(self.base as *mut libc::c_void, SPAN) };
    }
}

fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_fault as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_NODEFER;
            libc::sigemptyset(&mut action.sa_mask);
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGSEGV, &action, &mut old) == 0 {
                PREVIOUS = Some(old);
            }
        }
    });
}

extern "C" fn on_fault(signal: libc::c_int, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    unsafe {
        let address = (*info).si_addr() as usize;
        for view in &VIEWS {
            let base = view.load(Ordering::Acquire);
            if base != 0 && (base..base + SPAN).contains(&address) {
                let page = address & !0xFFF;
                libc::mmap(
                    page as *mut libc::c_void,
                    0x1000,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                    -1,
                    0,
                );
                if let Some(slot) = FAULTED.get(FAULTS.fetch_add(1, Ordering::Relaxed)) {
                    slot.store((page - base) as u32, Ordering::Relaxed);
                }
                return;
            }
        }
        let previous = std::ptr::addr_of!(PREVIOUS).read();
        match previous {
            Some(old) if old.sa_flags & libc::SA_SIGINFO != 0 && old.sa_sigaction > 1 => {
                let handler: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) = std::mem::transmute(old.sa_sigaction);
                handler(signal, info, context);
            }
            Some(old) if old.sa_sigaction > 1 => {
                let handler: extern "C" fn(libc::c_int) = std::mem::transmute(old.sa_sigaction);
                handler(signal);
            }
            _ => {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = libc::SIG_DFL;
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unmapped_page_reads_zeros_and_is_written_down() {
        let Some(view) = View::new() else {
            assert!(std::env::var_os("ZAKURO_TESTS_SKIP_NOTHING").is_none(), "no address space for a view here");
            return;
        };
        assert_eq!(unsafe { view.base().add(0x0EAB_CDEF).read_volatile() }, 0);
        let count = FAULTS.load(Ordering::Relaxed).min(FAULTED.len());
        assert!(FAULTED[..count].iter().any(|page| page.load(Ordering::Relaxed) == 0x0EAB_C000));
    }

    #[test]
    fn nothing_past_the_view_is_mapped() {
        let Some(view) = View::new() else {
            assert!(std::env::var_os("ZAKURO_TESTS_SKIP_NOTHING").is_none(), "no address space for a view here");
            return;
        };
        assert!(!view.map(0xFFFF_F000, 0x10_0000, -1, 0));
        let after = unsafe { view.base().add(SPAN) };
        let page = unsafe { libc::mmap(after.cast(), 0x1000, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE, -1, 0) };
        if page == after.cast() {
            unsafe { after.write_volatile(1) };
            view.unmap(0xFFFF_F000, 0x10_0000);
            assert_eq!(unsafe { after.read_volatile() }, 1);
            unsafe { libc::munmap(page, 0x1000) };
        }
    }
}
