//! scheduling hints for the background threads, which share the big cores
//! with the game's own threads.

use std::sync::atomic::{AtomicBool, Ordering};

/// the helper_threads_give_way setting, set before the helpers start.
pub static HELPERS_GIVE_WAY: AtomicBool = AtomicBool::new(true);

/// for a compile, decode or lookup thread to call as it starts: a little
/// below the game's threads when they want the same core, and on any core.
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
        // SAFETY: a plain call, 0 and 0 being the calling thread
        unsafe { setpriority(0, 0, 4) };
    }
}

/// undoes what a thread started late inherits from the emulation's, which
/// keeps off the slow cores, see avoid_slow_cores in zakuro-android.
pub(crate) fn any_core() {
    if !HELPERS_GIVE_WAY.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        unsafe extern "C" {
            fn sched_setaffinity(pid: i32, size: usize, mask: *const u64) -> i32;
        }
        // every core there could be; the system leaves out those not ours
        let all = [u64::MAX; 16];
        // SAFETY: a set of the size given, for the calling thread
        unsafe { sched_setaffinity(0, std::mem::size_of_val(&all), all.as_ptr()) };
    }
}
