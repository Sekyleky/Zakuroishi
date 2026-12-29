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

#[cfg(any(target_os = "android", target_os = "linux"))]
mod scheduling {
    use std::mem::{size_of, zeroed};
    use std::sync::OnceLock;

    pub(super) static SLOW_CORES: OnceLock<Vec<usize>> = OnceLock::new();

    pub(super) struct Placement {
        tid: libc::pid_t,
        foreground: libc::c_int,
        background: libc::c_int,
        cores: Option<(libc::cpu_set_t, libc::cpu_set_t)>,
    }

    fn nice(tid: libc::pid_t, value: libc::c_int) -> bool {
        unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, value) == 0 }
    }

    fn affinity(tid: libc::pid_t, set: &libc::cpu_set_t) -> bool {
        unsafe { libc::sched_setaffinity(tid, size_of::<libc::cpu_set_t>(), set) == 0 }
    }

    fn masks() -> Option<(libc::cpu_set_t, libc::cpu_set_t)> {
        let slow = SLOW_CORES.get()?;
        let (mut all, mut background) = unsafe { (zeroed(), zeroed()) };
        if unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut all) } != 0 {
            return None;
        }
        for &core in slow {
            if unsafe { libc::CPU_ISSET(core, &all) } {
                unsafe { libc::CPU_SET(core, &mut background) };
            }
        }
        let (slow, allowed) = unsafe { (libc::CPU_COUNT(&background), libc::CPU_COUNT(&all)) };
        (slow > 0 && slow < allowed).then_some((all, background))
    }

    pub(super) fn take_cores() {
        if let Some((_, slow)) = masks() {
            affinity(0, &slow);
        }
    }

    impl Placement {
        pub(super) fn start() -> Option<Self> {
            let tid = unsafe { libc::gettid() };
            let foreground = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
            let mut limit = unsafe { zeroed() };
            let can_return = unsafe { libc::getrlimit(libc::RLIMIT_NICE, &mut limit) == 0 }
                && super::can_restore_nice(foreground, limit.rlim_cur.into());
            let background = super::BACKGROUND_NICE.max(foreground);
            let background = if can_return && nice(tid, background) { background } else { foreground };
            let cores = masks().filter(|(_, slow)| affinity(tid, slow));
            log::info!("shader compiler scheduling nice={background} slow_cores={}", cores.is_some());
            if background == foreground && cores.is_none() {
                return None;
            }
            Some(Self { tid, foreground, background, cores })
        }

        pub(super) fn boost(&self) -> bool {
            let priority = self.background != self.foreground && nice(self.tid, self.foreground);
            let cores = self.cores.as_ref().is_some_and(|(all, _)| affinity(self.tid, all));
            priority || cores
        }

        pub(super) fn background(&self) {
            if self.background != self.foreground {
                nice(self.tid, self.background);
            }
            if let Some((_, slow)) = &self.cores {
                affinity(self.tid, slow);
            }
        }
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
const BACKGROUND_NICE: i32 = 10;

#[cfg(any(test, target_os = "android", target_os = "linux"))]
fn can_restore_nice(nice: i32, nice_limit: u64) -> bool {
    (-20..=19).contains(&nice) && nice_limit >= (20 - nice) as u64
}

pub fn set_compiler_slow_cores(cores: &[usize]) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    let _ = scheduling::SLOW_CORES.set(cores.iter().copied().filter(|&core| core < libc::CPU_SETSIZE as usize).collect());
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = cores;
}

#[cfg(feature = "vulkan")]
#[derive(Default)]
pub(crate) struct CompilerPriority {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    placement: Option<scheduling::Placement>,
}

#[cfg(feature = "vulkan")]
impl CompilerPriority {
    pub(crate) fn start() -> Self {
        if !crate::perf::compiler_background() {
            give_way();
            return Self::default();
        }
        any_core();
        #[cfg(any(target_os = "android", target_os = "linux"))]
        {
            Self { placement: scheduling::Placement::start() }
        }
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        Self::default()
    }

    pub(crate) fn boost(&self) -> bool {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        return self.placement.as_ref().is_some_and(scheduling::Placement::boost);
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        false
    }

    pub(crate) fn background(&self) {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if let Some(placement) = &self.placement {
            placement.background();
        }
    }
}

#[cfg(feature = "jit")]
pub(crate) fn background_jit(worker: usize) {
    if !crate::perf::compiler_background() {
        if worker == 0 {
            give_way();
        }
        return;
    }
    any_core();
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        scheduling::take_cores();
        let lowered = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, BACKGROUND_NICE) } == 0;
        log::info!("native shader compiler background nice={BACKGROUND_NICE} lowered={lowered}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_thread_is_only_lowered_when_it_may_return_to_its_nice() {
        assert!(!super::can_restore_nice(0, 0));
        assert!(!super::can_restore_nice(0, 19));
        assert!(super::can_restore_nice(0, 20));
        assert!(super::can_restore_nice(4, 16));
        assert!(!super::can_restore_nice(-4, 23));
        assert!(super::can_restore_nice(-4, 24));
    }
}
