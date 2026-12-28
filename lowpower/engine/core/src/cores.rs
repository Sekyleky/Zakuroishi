use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

const HELPERS: [&str; 2] = ["gpu", "gles"];

static OFF: AtomicBool = AtomicBool::new(true);
static PLACED: AtomicBool = AtomicBool::new(false);

pub fn allow(on: bool) {
    OFF.store(!on, Ordering::Relaxed);
}

pub fn allowed() -> bool {
    !OFF.load(Ordering::Relaxed)
}

pub fn helper_threads() -> Vec<i32> {
    let mut threads = Vec::new();
    for task in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
        let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        if HELPERS.contains(&name.trim_end()) {
            threads.extend(task.file_name().to_str().and_then(|id| id.parse::<i32>().ok()));
        }
    }
    threads
}

fn slow_cores(capacities: &[u32]) -> Vec<usize> {
    let fastest = capacities.iter().copied().max().unwrap_or(0);
    let slow: Vec<usize> = (0..capacities.len()).filter(|&core| capacities[core] * 2 < fastest).collect();
    if capacities.len() - slow.len() < 4 { Vec::new() } else { slow }
}

struct Cores {
    slow: Vec<usize>,
    others: libc::cpu_set_t,
    all: libc::cpu_set_t,
}

fn set_of(cores: impl Iterator<Item = usize>) -> libc::cpu_set_t {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    cores.for_each(|core| unsafe { libc::CPU_SET(core, &mut set) });
    set
}

fn cores() -> Option<&'static Cores> {
    static CORES: OnceLock<Option<Cores>> = OnceLock::new();
    CORES
        .get_or_init(|| {
            let capacity = |core| std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{core}/cpu_capacity")).ok()?.trim().parse().ok();
            let capacities: Vec<u32> = (0..libc::CPU_SETSIZE as usize).map_while(capacity).collect();
            let slow = slow_cores(&capacities);
            let others = set_of((0..capacities.len()).filter(|core| !slow.contains(core)));
            (!slow.is_empty()).then(|| Cores { slow, others, all: set_of(0..capacities.len()) })
        })
        .as_ref()
}

fn run_on(thread: libc::pid_t, set: &libc::cpu_set_t) -> bool {
    unsafe { libc::sched_setaffinity(thread, std::mem::size_of::<libc::cpu_set_t>(), set) == 0 }
}

pub(crate) fn keep_frame_threads_off_slow_cores() {
    if !cfg!(target_os = "android") {
        return;
    }
    let Some(cores) = cores() else { return };
    let frame_threads = || std::iter::once(0).chain(helper_threads());
    if !allowed() {
        if PLACED.swap(false, Ordering::Relaxed) {
            frame_threads().for_each(|thread| _ = run_on(thread, &cores.all));
        }
        return;
    }
    let on_slow = unsafe {
        let mut current: libc::cpu_set_t = std::mem::zeroed();
        libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut current) == 0 && cores.slow.iter().any(|&core| libc::CPU_ISSET(core, &current))
    };
    if on_slow && run_on(0, &cores.others) {
        frame_threads().for_each(|thread| _ = run_on(thread, &cores.others));
        if !PLACED.swap(true, Ordering::Relaxed) {
            log::info!("the frame threads keep off the slow cores {:?}", cores.slow);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_cores_are_left_only_where_four_fast_ones_remain() {
        let three_four_one = [280, 280, 280, 855, 855, 855, 855, 1024];
        let four_and_four = [325, 325, 325, 325, 1024, 1024, 1024, 1024];
        let two_and_six = [400, 400, 400, 400, 400, 400, 1024, 1024];
        let close_clusters = [790, 790, 790, 790, 1024, 1024, 1024, 1024];
        assert_eq!(slow_cores(&three_four_one), [0, 1, 2]);
        assert_eq!(slow_cores(&four_and_four), [0, 1, 2, 3]);
        assert!(slow_cores(&two_and_six).is_empty());
        assert!(slow_cores(&close_clusters).is_empty());
        assert!(slow_cores(&[1024; 8]).is_empty());
        assert!(slow_cores(&[]).is_empty());
    }

    #[test]
    fn helpers_are_found_by_name() {
        let (ready, started) = std::sync::mpsc::channel();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("gles".into())
            .spawn(move || {
                ready.send(unsafe { libc::gettid() }).unwrap();
                let _ = stopped.recv();
            })
            .unwrap();
        let id = started.recv().unwrap();
        assert!(helper_threads().contains(&id));
        assert!(!helper_threads().contains(&unsafe { libc::gettid() }));
        drop(stop);
        thread.join().unwrap();
    }
}
