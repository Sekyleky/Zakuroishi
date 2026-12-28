use std::sync::atomic::{AtomicI32, Ordering};

static LOG: AtomicI32 = AtomicI32::new(2);

const SIGNALS: [libc::c_int; 5] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT];

static mut PREVIOUS: [Option<libc::sigaction>; 5] = [None; 5];

pub fn watch(log: Option<libc::c_int>) {
    if let Some(log) = log {
        LOG.store(log, Ordering::Relaxed);
    }
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("the {} thread {info}", std::thread::current().name().unwrap_or("unnamed"));
        before(info);
    }));
    unsafe {
        for (slot, &signal) in SIGNALS.iter().enumerate() {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigemptyset(&mut action.sa_mask);
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, &action, &mut old) == 0 {
                PREVIOUS[slot] = Some(old);
            }
        }
    }
}

// signal handler: must not allocate
struct Line {
    bytes: [u8; 512],
    len: usize,
}

impl Line {
    fn text(&mut self, text: &[u8]) {
        let take = text.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + take].copy_from_slice(&text[..take]);
        self.len += take;
    }

    fn hex(&mut self, value: u64) {
        let mut digits = [0u8; 18];
        digits[..2].copy_from_slice(b"0x");
        for (i, digit) in digits[2..].iter_mut().enumerate() {
            *digit = b"0123456789abcdef"[(value >> (60 - i * 4)) as usize & 15];
        }
        let first = digits[2..].iter().position(|&digit| digit != b'0').unwrap_or(15);
        self.text(&digits[..2]);
        self.text(&digits[2 + first..]);
    }

    unsafe fn c_text(&mut self, text: *const libc::c_char) {
        if !text.is_null() {
            self.text(std::ffi::CStr::from_ptr(text).to_bytes());
        }
    }

    unsafe fn place(&mut self, address: u64) {
        self.hex(address);
        let mut found: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(address as *const libc::c_void, &mut found) != 0 {
            self.text(b" ");
            let name = std::ffi::CStr::from_ptr(found.dli_fname).to_bytes();
            self.text(name.rsplit(|&byte| byte == b'/').next().unwrap_or(name));
            self.text(b"+");
            self.hex(address - found.dli_fbase as u64);
            if !found.dli_sname.is_null() {
                self.text(b" ");
                self.c_text(found.dli_sname);
            }
        }
    }
}

unsafe fn abort_message() -> Option<*const libc::c_char> {
    let maps = libc::open(c"/proc/self/maps".as_ptr(), libc::O_RDONLY);
    if maps < 0 {
        return None;
    }
    let (mut chunk, mut line, mut found) = ([0u8; 256], Line { bytes: [0; 512], len: 0 }, None);
    'read: loop {
        let read = libc::read(maps, chunk.as_mut_ptr() as *mut libc::c_void, chunk.len());
        if read <= 0 {
            break;
        }
        for &byte in &chunk[..read as usize] {
            if byte != b'\n' {
                line.text(&[byte]);
                continue;
            }
            let text = &line.bytes[..line.len];
            if text.ends_with(b"[anon:abort message]") {
                let digits = text.iter().take_while(|byte| byte.is_ascii_hexdigit());
                found = Some(digits.fold(0u64, |at, &digit| at << 4 | (digit as char).to_digit(16).unwrap_or(0) as u64));
                break 'read;
            }
            line.len = 0;
        }
    }
    libc::close(maps);
    found.map(|at| (at + 24) as *const libc::c_char)
}

#[cfg(target_arch = "aarch64")]
unsafe fn frames(mut frame: u64, sp: u64) {
    for _ in 0..16 {
        if frame % 16 != 0 || frame < sp || frame >= sp + (1 << 20) {
            return;
        }
        let (next, mut back) = (*(frame as *const u64), *((frame + 8) as *const u64));
        std::arch::asm!("hint #7", inout("x30") back);
        if back == 0 {
            return;
        }
        let mut line = Line { bytes: [0; 512], len: 0 };
        line.text(b"  from ");
        line.place(back);
        line.text(b"\n");
        libc::write(LOG.load(Ordering::Relaxed), line.bytes.as_ptr() as *const libc::c_void, line.len);
        if next <= frame {
            return;
        }
        frame = next;
    }
}

extern "C" fn on_signal(signal: libc::c_int, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    // SAFETY: the kernel hands a valid siginfo and context, and what follows writes and looks up without allocating
    unsafe {
        let mut line = Line { bytes: [0; 512], len: 0 };
        line.text(b"fatal signal ");
        line.c_text(libc::strsignal(signal));
        line.text(b" in the ");
        let mut name = [0u8; 17];
        libc::prctl(libc::PR_GET_NAME, name.as_mut_ptr());
        line.c_text(name.as_ptr() as *const libc::c_char);
        line.text(b" thread");
        if matches!(signal, libc::SIGSEGV | libc::SIGBUS) {
            line.text(b" reading or writing ");
            line.hex((*info).si_addr() as u64);
        }
        let context = &*(context as *const libc::ucontext_t);
        #[cfg(target_arch = "aarch64")]
        let (pc, caller) = (context.uc_mcontext.pc, Some(context.uc_mcontext.regs[30]));
        #[cfg(target_arch = "x86_64")]
        let (pc, caller) = (context.uc_mcontext.gregs[libc::REG_RIP as usize] as u64, None::<u64>);
        line.text(b", at ");
        line.place(pc);
        if let Some(caller) = caller {
            line.text(b", called from ");
            line.place(caller);
        }
        line.text(b"\n");
        libc::write(LOG.load(Ordering::Relaxed), line.bytes.as_ptr() as *const libc::c_void, line.len);
        zakuro_gpu::note_compiler_crash(LOG.load(Ordering::Relaxed), pc);
        if let Some(message) = abort_message() {
            let mut line = Line { bytes: [0; 512], len: 0 };
            line.text(b"abort message: ");
            line.c_text(message);
            line.text(b"\n");
            libc::write(LOG.load(Ordering::Relaxed), line.bytes.as_ptr() as *const libc::c_void, line.len);
        }
        #[cfg(target_arch = "aarch64")]
        frames(context.uc_mcontext.regs[29], context.uc_mcontext.sp);
        let slot = SIGNALS.iter().position(|&s| s == signal).unwrap_or(0);
        let mut previous = std::ptr::addr_of!(PREVIOUS).read()[slot].unwrap_or_else(|| std::mem::zeroed());
        if previous.sa_sigaction == on_signal as *const () as usize {
            previous.sa_sigaction = libc::SIG_DFL;
        }
        libc::sigaction(signal, &previous, std::ptr::null_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abort_message_from_its_mapping() {
        use std::os::fd::AsRawFd;
        let dir = std::env::temp_dir().join(format!("abort-message-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let named = dir.join("[anon:abort message]");
        let mut page = [0u8; 4096];
        page[24..42].copy_from_slice(b"hwuiTask0 gave up\0");
        std::fs::write(&named, page).unwrap();
        let file = std::fs::File::open(&named).unwrap();
        unsafe {
            let map = libc::mmap(std::ptr::null_mut(), page.len(), libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0);
            assert_ne!(map, libc::MAP_FAILED);
            assert_eq!(std::ffi::CStr::from_ptr(abort_message().unwrap()).to_bytes(), b"hwuiTask0 gave up");
            libc::munmap(map, page.len());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    #[inline(never)]
    fn frames_walk_the_stack() {
        let mut ends = [0; 2];
        unsafe {
            libc::pipe(ends.as_mut_ptr());
            LOG.store(ends[1], Ordering::Relaxed);
            let (frame, sp): (u64, u64);
            std::arch::asm!("mov {}, x29", "mov {}, sp", out(reg) frame, out(reg) sp);
            frames(frame, sp);
            libc::close(ends[1]);
            let mut out = [0u8; 8192];
            let read = libc::read(ends[0], out.as_mut_ptr() as *mut libc::c_void, out.len());
            let out = String::from_utf8_lossy(&out[..read.max(0) as usize]).into_owned();
            assert!(out.lines().count() >= 2 && out.lines().all(|line| line.starts_with("  from 0x")), "{out}");
        }
    }
}
