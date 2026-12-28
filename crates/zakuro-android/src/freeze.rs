use crate::settings::Advanced;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zakuro_core::kernel::{object::KObject, thread::ThreadStatus, Kernel};
use zakuro_core::System;

const STILL_MS: u64 = 10_000;
const GAP_MS: u64 = 5_000;
const MOST: u32 = 3;
const THREADS: usize = 32;

#[derive(Clone, Copy)]
pub enum Stage {
    Events,
    Commands,
    Between,
    Emulating,
    Presenting,
}
const STAGES: [&str; 5] = ["window events", "commands", "between frames", "emulating a frame", "presenting"];

#[derive(Default)]
struct Still {
    since: u64,
    last: u64,
    pictures: u64,
    said: bool,
}

impl Still {
    fn tick(&mut self, now: u64, running: bool, pictures: u64, blocks: u32) -> Option<u64> {
        let away = now.saturating_sub(std::mem::replace(&mut self.last, now)) >= GAP_MS;
        let drew = pictures != self.pictures;
        self.pictures = pictures;
        if drew {
            self.said = false;
        }
        if drew || away || !running {
            self.since = now;
            return None;
        }
        let still = now.saturating_sub(self.since);
        if self.said || blocks >= MOST || still < STILL_MS {
            return None;
        }
        self.said = true;
        Some(still / 1000)
    }
}

fn stuck(now: u64, beat: u64, armed: bool, said: u64, blocks: u32) -> Option<u64> {
    let gone = now.saturating_sub(beat);
    (armed && beat != said && blocks < MOST && gone >= STILL_MS).then_some(gone / 1000)
}

#[derive(Default)]
struct Shared {
    beat: AtomicU64,
    armed: AtomicBool,
    stage: AtomicU32,
    blocks: AtomicU32,
    over: AtomicBool,
}

pub struct Watch {
    start: Instant,
    still: Still,
    shared: Arc<Shared>,
}

impl Watch {
    pub fn new() -> Watch {
        let (start, shared) = (Instant::now(), Arc::new(Shared::default()));
        let seen = shared.clone();
        let _ = std::thread::Builder::new().name("freeze watch".into()).spawn(move || {
            let mut said = u64::MAX;
            while !seen.over.load(Relaxed) {
                std::thread::sleep(Duration::from_secs(2));
                let (beat, stage) = (seen.beat.load(Relaxed), seen.stage.load(Relaxed) as usize);
                let armed = seen.armed.load(Relaxed) && stage != Stage::Commands as usize;
                let Some(seconds) = stuck(start.elapsed().as_millis() as u64, beat, armed, said, seen.blocks.load(Relaxed)) else {
                    continue;
                };
                said = beat;
                let block = seen.blocks.fetch_add(1, Relaxed) + 1;
                log::warn!("freeze {block}/{MOST}: the main loop has not come back for {seconds} s, last started: {}, GPU wait: {}. The emulated threads can't be read from here.",
                    STAGES[stage], yes(zakuro_gpu::GPU_WAITING.load(Relaxed)));
            }
        });
        Watch { start, still: Still::default(), shared }
    }

    pub fn at(&self, stage: Stage) {
        self.shared.stage.store(stage as u32, Relaxed);
    }

    pub fn look(&mut self, running: bool, system: Option<&System>, settings: &Advanced, resolution: u32) {
        let now = self.start.elapsed().as_millis() as u64;
        let running = running && system.is_some();
        self.at(Stage::Events);
        self.shared.beat.store(now, Relaxed);
        self.shared.armed.store(running, Relaxed);
        let pictures = zakuro_core::GAME_FRAMES.load(Relaxed);
        let blocks = self.shared.blocks.load(Relaxed);
        if let (Some(seconds), Some(system)) = (self.still.tick(now, running, pictures, blocks), system) {
            let block = self.shared.blocks.fetch_add(1, Relaxed) + 1;
            log::warn!("freeze {block}/{MOST}: {seconds} s without a new picture, the main loop runs, GPU wait: {}",
                yes(zakuro_gpu::GPU_WAITING.load(Relaxed)));
            log::warn!("freeze {block}/{MOST}: {}", settings_line(settings, resolution));
            let registers = [system.cpu.regs[15], system.cpu.regs[14], system.cpu.regs[13]];
            for line in threads(&system.kernel, registers, system.cpu.cycles) {
                log::warn!("freeze {block}/{MOST}: {line}");
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.shared.armed.store(false, Relaxed);
        self.shared.over.store(true, Relaxed);
    }
}

fn yes(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

fn settings_line(settings: &Advanced, resolution: u32) -> String {
    let mut line = format!("settings resolution={resolution}");
    macro_rules! add {
        ($($name:ident)*) => { $(line += &format!(" {}={:?}", stringify!($name), settings.$name);)* };
    }
    add!(hardware_renderer custom_driver gpu_readback shader_mode shader_execution shader_compilation
        cpu_shader_jit shade_ahead kept_arrays tile_passes safe_gpu_shaders turnip_sysmem
        stock_driver_descriptor_sets vsync_pacing follow_screen
        short_vsync_queue pooled_uploads upload_size_budget threaded_picture_copy fast_texture_decode skip_unseen_right_eye follow_right_eye_copies
        async_pack_lookup texture_upscale anisotropy warm_vertex_programs warm_pipelines
        warm_before_start ready_fallbacks prepare_from_game share_vertex_code exact_ahead interpolate
        frame_generation run_ahead rewind skip_idle_loops aot native_mods new_3ds request_wait_idle
        speed_limit frame_cap third_frame_in_flight pre_rotate fit_resolution half_step_resolution
        lean_passes cull_first lean_helpers);
    line
}

fn threads(kernel: &Kernel, current: [u32; 3], cycles: u64) -> Vec<String> {
    let live = kernel.threads.iter().enumerate()
        .filter(|(_, thread)| !matches!(thread.status, ThreadStatus::Dead | ThreadStatus::Dormant));
    let mut lines: Vec<String> = live.clone().take(THREADS).map(|(id, thread)| {
        let regs = &thread.context.regs;
        let [pc, lr, sp] = if kernel.current_thread == Some(id as u32) { current } else { [regs[15], regs[14], regs[13]] };
        let mut line = format!("thread {id} {:?} pc={pc:08X} lr={lr:08X} sp={sp:08X} priority={}", thread.status, thread.priority);
        if let Some(call) = thread.wait_syscall.filter(|_| thread.status.is_blocked()) {
            line += &format!(" in {call:?}");
        }
        if let Some(address) = thread.wait_address {
            line += &format!(" address={address:08X}");
        }
        if let Some(tick) = thread.wakeup_at {
            line += &format!(" wakes in {} ms", tick.saturating_sub(cycles) / 268_112);
        }
        if !thread.wait_objects.is_empty() {
            let objects: Vec<String> = thread.wait_objects.iter().map(|&object| {
                let what = match kernel.objects.get(object) {
                    None => "gone".to_owned(),
                    Some(KObject::ClientSession(session)) => format!("session {}", session.service),
                    Some(KObject::Thread(id)) => format!("thread {id}"),
                    Some(KObject::Mutex(mutex)) => mutex.owner.map_or("free mutex".to_owned(), |owner| format!("mutex of thread {owner}")),
                    Some(other) => other.type_name().to_owned(),
                };
                format!("#{} {what}", object.0)
            }).collect();
            line += &format!(" waits for {} of [{}]", if thread.wait_all { "all" } else { "any" }, objects.join(", "));
        }
        line
    }).collect();
    let more = live.count().saturating_sub(THREADS);
    if more > 0 {
        lines.push(format!("and {more} more threads"));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use zakuro_core::kernel::sync::{Event, ResetType};
    use zakuro_core::memory::MemoryRegion;

    fn turns(still: &mut Still, from: u64, to: u64, running: bool, pictures: u64, blocks: u32) -> Vec<u64> {
        (from..=to).filter_map(|second| still.tick(second * 1000, running, pictures, blocks)).collect()
    }

    #[test]
    fn ten_running_seconds_without_a_picture_are_written_once() {
        let mut still = Still::default();
        assert!(turns(&mut still, 0, 9, true, 1, 0).is_empty());
        assert_eq!(turns(&mut still, 10, 60, true, 1, 0), [10]);
        assert!(turns(&mut still, 61, 70, false, 1, 1).is_empty());
        assert!(turns(&mut still, 71, 90, true, 1, 1).is_empty());
        assert_eq!(turns(&mut still, 91, 120, true, 2, 1), [10]);
        assert!(turns(&mut still, 121, 150, true, 3, MOST).is_empty());
    }

    #[test]
    fn a_held_game_is_not_frozen() {
        let mut still = Still::default();
        assert!(turns(&mut still, 0, 100, false, 1, 0).is_empty());
        assert!(turns(&mut still, 101, 109, true, 1, 0).is_empty());
        assert_eq!(turns(&mut still, 110, 112, true, 1, 0), [10]);
    }

    #[test]
    fn time_the_loop_was_away_does_not_count() {
        let mut still = Still::default();
        assert!(turns(&mut still, 0, 8, true, 1, 0).is_empty());
        assert!(turns(&mut still, 20, 29, true, 1, 0).is_empty());
        assert_eq!(turns(&mut still, 30, 30, true, 1, 0), [10]);
    }

    #[test]
    fn a_loop_that_stays_away_is_said_once() {
        assert_eq!(stuck(9_999, 0, true, u64::MAX, 0), None);
        assert_eq!(stuck(10_000, 0, true, u64::MAX, 0), Some(10));
        assert_eq!(stuck(30_000, 0, true, 0, 1), None);
        assert_eq!(stuck(30_000, 0, false, u64::MAX, 0), None);
        assert_eq!(stuck(30_000, 0, true, u64::MAX, MOST), None);
    }

    #[test]
    fn each_live_thread_gets_a_line() {
        let mut kernel = Kernel::new(0, MemoryRegion::Application, 0x1400_0000);
        for priority in [0x30, 0x18, 0x20] {
            kernel.create_thread("t", 0x0010_0000, 0x1000_0000, 0, priority, 0);
        }
        let event = kernel.objects.insert(KObject::Event(Event::new(ResetType::OneShot, "")));
        kernel.current_thread = Some(1);
        kernel.begin_wait(vec![event], false, None, 0);
        kernel.thread_mut(1).wait_syscall = Some(zakuro_core::kernel::thread::WaitSyscall::WaitSynchronization1);
        kernel.current_thread = Some(0);
        kernel.thread_mut(0).status = ThreadStatus::Running;
        kernel.thread_mut(2).status = ThreadStatus::Dead;
        let lines = threads(&kernel, [0x0010_0040, 0x0010_0020, 0x0FFF_FF00], 0);
        println!("freeze 1/3: {}", settings_line(&Advanced::default(), 3));
        for line in &lines {
            println!("freeze 1/3: {line}");
        }
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "thread 0 Running pc=00100040 lr=00100020 sp=0FFFFF00 priority=48");
        assert!(lines[1].starts_with("thread 1 WaitSync pc=00100000") && lines[1].contains(" in WaitSynchronization1 waits for any of [#") && lines[1].ends_with(" Event]"), "{}", lines[1]);
    }
}
