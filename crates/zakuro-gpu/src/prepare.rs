use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

pub const COMPILED_PIPELINES: usize = 0;
pub const COMPILED_PROGRAMS: usize = 1;
pub const ON_DRAW_COMPILES: usize = 2;
pub const ON_DRAW_NS: usize = 3;
pub const CACHE_LOOKS: usize = 4;
pub const CACHE_LOOK_NS: usize = 5;
pub const GENERAL_DRAWS: usize = 6;
pub const WAITING_BATCHES: usize = 7;

pub static COMPILE_WORK: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
pub const COMPILE_WORK_NAMES: [&str; 8] = ["pipelines", "programs", "on_draw", "on_draw_ns", "looks", "look_ns", "general_draws", "waiting_batches"];

static PLAYING: AtomicBool = AtomicBool::new(false);
static AHEAD_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static APP_BUILD: Mutex<String> = Mutex::new(String::new());

pub fn set_app_build(build: &str) {
    *APP_BUILD.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = build.to_owned();
}

pub fn app_build() -> String {
    APP_BUILD.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

pub fn set_playing(playing: bool) {
    PLAYING.store(playing, Ordering::Relaxed);
}

pub fn playing() -> bool {
    PLAYING.load(Ordering::Relaxed)
}

pub fn count_compile_work(slot: usize, add: u64) {
    add_while(playing(), &COMPILE_WORK[slot], add);
}

fn add_while(playing: bool, counter: &AtomicU64, add: u64) {
    if playing {
        counter.fetch_add(add, Ordering::Relaxed);
    }
}

pub fn set_ahead_dir(dir: Option<PathBuf>) {
    *AHEAD_DIR.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = dir;
}

pub fn ahead_dir() -> Option<PathBuf> {
    AHEAD_DIR.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_work_counts_only_while_playing() {
        let counter = AtomicU64::new(0);
        add_while(false, &counter, 5);
        assert_eq!(counter.load(Ordering::Relaxed), 0);
        add_while(true, &counter, 5);
        add_while(true, &counter, 2);
        assert_eq!(counter.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn the_scan_folder_is_kept_until_replaced() {
        set_ahead_dir(Some(PathBuf::from("vertex")));
        assert_eq!(ahead_dir(), Some(PathBuf::from("vertex")));
        set_ahead_dir(None);
        assert_eq!(ahead_dir(), None);
    }
}
