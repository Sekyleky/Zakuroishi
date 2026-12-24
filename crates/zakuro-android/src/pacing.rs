use std::time::{Duration, Instant};

/// Back off when prediction costs more than a frame. Avoid repeated stutters
/// on heavy scenes by spacing unsuccessful retries farther apart.
#[derive(Default)]
pub(crate) struct RunAheadBudget {
    cooldown: u32,
    retry: u32,
    samples: u32,
    work: Duration,
}

impl RunAheadBudget {
    pub fn backing_off(&self) -> bool { self.cooldown != 0 }

    pub fn ready(&mut self) -> bool {
        if self.cooldown == 0 { return true; }
        self.cooldown -= 1;
        false
    }

    pub fn record(&mut self, work: Duration) {
        self.work += work;
        self.samples += 1;
        if self.samples == 6 || work > Duration::from_millis(35) {
            if self.work > Duration::from_millis(100) || work > Duration::from_millis(35) {
                self.retry = (self.retry * 2).clamp(180, 1800);
                self.cooldown = self.retry;
            } else {
                self.retry = 0;
            }
            self.samples = 0;
            self.work = Duration::ZERO;
        }
    }
}

#[test]
fn run_ahead_recovers_after_sustained_overload() {
    let mut budget = RunAheadBudget::default();
    for _ in 0..12 { budget.record(Duration::from_millis(10)); }
    assert!(budget.ready());
    for _ in 0..6 { budget.record(Duration::from_millis(20)); }
    for _ in 0..180 { assert!(!budget.ready()); }
    assert!(budget.ready());
    budget.record(Duration::from_millis(45));
    for _ in 0..360 { assert!(!budget.ready()); }
    assert!(budget.ready());
}

/// Guest cycles measure game-clock progress even when presentation skips or repeats pictures.
pub(crate) fn emulation_rates(cycles: u64, elapsed: Duration, frame_cycles: u64) -> (f64, f64) {
    if elapsed.is_zero() { return (0.0, 0.0); }
    let cycles_per_second = cycles as f64 / elapsed.as_secs_f64();
    (cycles_per_second / frame_cycles as f64, cycles_per_second / 268_111_856.0 * 100.0)
}

/// Decides when a 120 Hz guest is too slow and drops to 60: four seconds of real play in a row.
#[derive(Default)]
pub(crate) struct SlowWatch {
    calm: Option<Instant>,
    slow: u32,
}

impl SlowWatch {
    /// Windows starting before `until` do not count (start, resume, state load, speed change).
    pub(crate) fn ignore_until(&mut self, until: Instant) {
        self.calm = self.calm.max(Some(until));
        self.slow = 0;
    }

    /// Takes one stats window. A long one held a load, shader compiles stall any device, and a
    /// speed setting other than 100 % is the player's choice: each starts the count over.
    pub(crate) fn drops_to_60(&mut self, start: Instant, elapsed: Duration, setting: i32, compiled: bool, speed: f64) -> bool {
        let play = self.calm.is_none_or(|calm| start >= calm)
            && elapsed < Duration::from_secs(2) && setting == 100 && !compiled;
        self.slow = if play && speed < 95.0 { self.slow + 1 } else { 0 };
        self.slow >= 4
    }
}

/// Interpolation and frame generation only add to a 60 Hz game, never one that just fell from 120.
pub(crate) fn may_add_pictures(guest_rate: u32, dropped_from_120: bool) -> bool {
    guest_rate == 60 && !dropped_from_120
}

/// Keep alternating heavy/cheap guest ticks on the same timeline, with at most one step of debt.
pub(crate) fn next_deadline(deadline: Instant, now: Instant, step: Duration) -> Instant {
    (deadline + step).max(now.checked_sub(step).unwrap_or(now))
}

/// frames between looks at how fast vsync pacing runs, 2 s on a 60 Hz panel.
pub(crate) const PACE_WINDOW: u32 = 120;

/// whether frames paced by vsync came faster than a 60 Hz panel can show them.
pub(crate) fn outruns_60(frames: u32, elapsed: Duration) -> bool {
    frames as f64 > 60.5 * elapsed.as_secs_f64()
}

/// whether frame generation's two presents per frame run into a panel held at 60 Hz: the loop then
/// runs at half speed, game included, with nothing else wrong. a GPU that can't keep up lands elsewhere.
pub(crate) fn held_at_60(frames: u32, elapsed: Duration) -> bool {
    let fps = frames as f64 / elapsed.as_secs_f64();
    (29.0..31.0).contains(&fps)
}

/// The cores less than half as fast as the fastest, by each one's capacity.
/// None unless four others are left, for the emulation and its three helpers.
pub(crate) fn slow_cores(capacities: &[u32]) -> Vec<usize> {
    let fastest = capacities.iter().copied().max().unwrap_or(0);
    let slow: Vec<usize> = (0..capacities.len()).filter(|&core| capacities[core] * 2 < fastest).collect();
    if capacities.len() - slow.len() < 4 { Vec::new() } else { slow }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_cores_are_left_only_where_four_fast_ones_remain() {
        assert_eq!(slow_cores(&[280, 280, 280, 855, 855, 855, 855, 1024]), [0, 1, 2]);
        assert!(slow_cores(&[380, 380, 380, 380, 380, 380, 1024, 1024]).is_empty());
        assert!(slow_cores(&[790, 790, 790, 790, 790, 790, 1024, 1024]).is_empty());
        assert!(slow_cores(&[]).is_empty());
    }

    #[test]
    fn only_four_slow_seconds_of_play_in_a_row_drop_120_to_60() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut watch = SlowWatch::default();
        let slow = |watch: &mut SlowWatch| watch.drops_to_60(start, second, 100, false, 50.0);
        // every kind of excluded or fast window starts the count over
        for (elapsed, setting, compiled, speed) in [
            (second * 3, 100, false, 50.0),
            (second, 50, false, 50.0),
            (second, 0, false, 50.0),
            (second, 100, true, 50.0),
            (second, 100, false, 99.0),
        ] {
            assert!(!slow(&mut watch) && !slow(&mut watch) && !slow(&mut watch));
            assert!(!watch.drops_to_60(start, elapsed, setting, compiled, speed));
        }
        assert!(!slow(&mut watch) && !slow(&mut watch) && !slow(&mut watch));
        assert!(slow(&mut watch));
    }

    #[test]
    fn windows_inside_a_grace_period_do_not_count() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut watch = SlowWatch::default();
        watch.ignore_until(start + second * 15);
        watch.ignore_until(start + second * 5); // a resume never shortens the start grace
        for at in 0..18 {
            assert!(!watch.drops_to_60(start + second * at, second, 100, false, 50.0), "{at}");
        }
        assert!(watch.drops_to_60(start + second * 18, second, 100, false, 50.0));
        watch.ignore_until(start + second * 20); // a state load starts over
        assert!(!watch.drops_to_60(start + second * 21, second, 100, false, 50.0));
    }

    #[test]
    fn a_game_dropped_from_120_gets_no_extra_pictures() {
        assert!(may_add_pictures(60, false));
        assert!(!may_add_pictures(60, true));
        assert!(!may_add_pictures(120, false));
    }

    #[test]
    fn two_presents_a_frame_on_a_60_hz_panel_count_as_held() {
        let window = |fps: f64| Duration::from_secs_f64(PACE_WINDOW as f64 / fps);
        assert!(held_at_60(PACE_WINDOW, window(30.0)));
        assert!(!held_at_60(PACE_WINDOW, window(60.0)));
        assert!(!held_at_60(PACE_WINDOW, window(48.0)));
    }

    #[test]
    fn only_a_panel_faster_than_60_counts_as_outrunning_it() {
        let window = |fps: f64| Duration::from_secs_f64(PACE_WINDOW as f64 / fps);
        assert!(outruns_60(PACE_WINDOW, window(61.0)));
        assert!(!outruns_60(PACE_WINDOW, window(60.04)));
        assert!(!outruns_60(PACE_WINDOW, window(30.0)));
    }

    #[test]
    fn speed_comes_from_guest_time_not_present_count() {
        assert_eq!(emulation_rates(0, Duration::ZERO, zakuro_core::CYCLES_PER_FRAME), (0.0, 0.0));
        let (fps, speed) = emulation_rates(268_111_856, Duration::from_secs(1), zakuro_core::CYCLES_PER_FRAME / 2);
        assert!(fps > 119.0 && fps < 120.0);
        assert_eq!(speed, 100.0);
        for speed in [1, 3, 4] {
            let (fps, percent) = emulation_rates(268_111_856 * speed, Duration::from_secs(1), zakuro_core::CYCLES_PER_FRAME);
            assert!((percent - speed as f64 * 100.0).abs() < 0.0001);
            assert!((fps - 268_111_856.0 / zakuro_core::CYCLES_PER_FRAME as f64 * speed as f64).abs() < 0.0001);
        }
    }

    #[test]
    fn alternating_heavy_and_cheap_ticks_keep_the_timeline() {
        let start = Instant::now();
        let step = Duration::from_millis(16);
        let after_heavy = next_deadline(start, start + Duration::from_millis(20), step);
        assert_eq!(after_heavy, start + step);
        let after_cheap = next_deadline(after_heavy, start + Duration::from_millis(21), step);
        assert_eq!(after_cheap, start + step * 2);
    }

    #[test]
    fn long_pause_keeps_at_most_one_step_of_debt() {
        let start = Instant::now();
        let step = Duration::from_millis(16);
        let now = start + Duration::from_secs(10);
        assert_eq!(next_deadline(start, now, step), now - step);
    }

    #[test]
    fn light_non_fifo_frames_keep_the_configured_interval() {
        let start = Instant::now();
        let step = Duration::from_millis(20);
        let first = next_deadline(start, start + Duration::from_millis(2), step);
        let second = next_deadline(first, first + Duration::from_millis(2), step);
        assert_eq!(first, start + step);
        assert_eq!(second, start + step * 2);
    }
}
