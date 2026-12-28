use std::sync::atomic::{AtomicBool, Ordering};

pub static HELPERS_GIVE_WAY: AtomicBool = AtomicBool::new(true);

pub(crate) fn give_way() {
    if !HELPERS_GIVE_WAY.load(Ordering::Relaxed) {
        return;
    }
    any_core();
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, priority: i32) -> i32;
        }
        unsafe { setpriority(0, 0, 4) };
    }
}

pub(crate) fn any_core() {
    if !HELPERS_GIVE_WAY.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        unsafe extern "C" {
            fn sched_setaffinity(pid: i32, size: usize, mask: *const u64) -> i32;
        }
        let all = [u64::MAX; 16];
        unsafe { sched_setaffinity(0, std::mem::size_of_val(&all), all.as_ptr()) };
    }
}
