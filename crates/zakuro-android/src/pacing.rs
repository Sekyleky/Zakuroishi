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

/// How long Android is told a frame may take: the pacing interval, or a quarter of the game's
/// frame without a speed limit. `tight` asks for a quarter of the interval, so the cores stay
/// fast instead of idling between frames; unlimited speed is that tight already.
pub(crate) fn hint_target(interval: Duration, frame_time: Duration, tight: bool) -> Duration {
    if interval.is_zero() { frame_time / 4 } else if tight { interval / 4 } else { interval }
}

/// Whether a frame's time is reported. With the helpers in the session it is not without a
/// speed limit (fast-forward, filming): there is no frame time to aim for then.
pub(crate) fn hint_reports(interval: Duration, helpers: bool) -> bool {
    !(helpers && interval.is_zero())
}

#[test]
fn hint_target_follows_the_pacing() {
    let frame = Duration::from_micros(16_000);
    assert_eq!(hint_target(frame, frame, false), frame);
    assert_eq!(hint_target(frame / 2, frame, false), frame / 2); // 120 FPS or 200% speed
    assert_eq!(hint_target(frame, frame, true), frame / 4);
    assert_eq!(hint_target(Duration::ZERO, frame, false), frame / 4);
    assert_eq!(hint_target(Duration::ZERO, frame, true), frame / 4);
    assert!(hint_reports(Duration::ZERO, false) && hint_reports(frame, true));
    assert!(!hint_reports(Duration::ZERO, true));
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

/// the panel rate to ask for: the player's choice where the panel offers it. none for Auto, for a
/// panel without it, and for a choice below what the game needs (a 120 FPS patch under 60).
pub(crate) fn choose_refresh(offered: &[f32], wanted: Option<f32>, needed: u32) -> Option<f32> {
    let wanted = wanted.filter(|&hz| hz + 2.0 >= needed as f32)?;
    offered.iter().copied().filter(|&hz| (hz - wanted).abs() < 2.0).min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs()))
}

/// how often each tick's picture is presented: twice for a 60 Hz game on a panel the player put at
/// 120 Hz, so it holds exactly two refreshes. frame generation presents on its own.
pub(crate) fn presents_per_tick(chosen: Option<f32>, panel_hz: f64, guest_rate: u32, vsync: bool, generating: bool) -> u32 {
    let doubled = chosen.is_some_and(|hz| hz > 100.0) && (panel_hz - 120.0).abs() < 2.5 && guest_rate == 60 && vsync && !generating;
    if doubled { 2 } else { 1 }
}

/// what the display did with a benchmark window's pictures: the median, 95th percentile and longest
/// time one stayed up, ms, and the percent that stayed within half a refresh of `expected_ms`.
pub(crate) fn cadence(shown_at_ns: &[u64], refresh_ms: f64, expected_ms: f64) -> (f64, f64, f64, f64) {
    // a pause, a menu or a rebuilt swapchain is no frame interval
    let mut held: Vec<f64> = shown_at_ns.windows(2).map(|pair| pair[1].saturating_sub(pair[0]) as f64 / 1e6).filter(|&ms| ms > 0.0 && ms < 500.0).collect();
    if held.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    held.sort_by(f64::total_cmp);
    let at = |percent: usize| held[(held.len() - 1) * percent / 100];
    let on_time = held.iter().filter(|&&ms| (ms - expected_ms).abs() <= refresh_ms / 2.0).count();
    (at(50), at(95), at(100), on_time as f64 * 100.0 / held.len() as f64)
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

/// whether to tell the player that a mod's code is not built: only when it really is not loaded and
/// the interpreter is seen doing a part of the work that costs speed. an unmodded game measures 0.02%.
pub(crate) fn mod_code_note(missing: bool, interpreted_pct: f64) -> bool {
    missing && interpreted_pct >= 5.0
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
    fn the_mod_code_note_needs_missing_code_and_a_measured_share() {
        assert!(mod_code_note(true, 21.0));
        assert!(!mod_code_note(true, 0.02));
        assert!(!mod_code_note(false, 21.0));
    }

    #[test]
    fn the_refresh_asked_for_is_the_choice_the_panel_has() {
        let panel = [60.000004, 120.00001];
        assert_eq!(choose_refresh(&panel, None, 60), None);
        assert_eq!(choose_refresh(&panel, Some(120.0), 60), Some(120.00001));
        assert_eq!(choose_refresh(&panel, Some(60.0), 60), Some(60.000004));
        assert_eq!(choose_refresh(&panel, Some(60.0), 120), None, "a 120 FPS game is not held at 60");
        assert_eq!(choose_refresh(&[60.0, 144.0], Some(120.0), 60), None, "never 144 for 60 FPS");
        assert_eq!(choose_refresh(&[60.0], Some(120.0), 60), None);
    }

    #[test]
    fn a_60_hz_game_holds_two_refreshes_only_on_a_panel_at_120() {
        let chosen = Some(120.0);
        assert_eq!(presents_per_tick(chosen, 120.0, 60, true, false), 2);
        assert_eq!(presents_per_tick(chosen, 119.88, 60, true, false), 2);
        for (chosen, panel, guest, vsync, generating) in [(None, 120.0, 60, true, false), (Some(60.0), 120.0, 60, true, false),
            (chosen, 60.0, 60, true, false), (chosen, 144.0, 60, true, false), (chosen, 120.0, 120, true, false),
            (chosen, 120.0, 60, false, false), (chosen, 120.0, 60, true, true)] {
            assert_eq!(presents_per_tick(chosen, panel, guest, vsync, generating), 1);
        }
    }

    #[test]
    fn cadence_counts_pictures_that_stayed_their_time() {
        let at = |ms: &[f64]| ms.iter().map(|&ms| (ms * 1e6) as u64).collect::<Vec<_>>();
        let (p50, p95, worst, on_time) = cadence(&at(&[0.0, 8.33, 16.67, 25.0, 50.0, 58.33, 2000.0]), 8.333, 8.333);
        assert!((p50 - 8.33).abs() < 0.02 && (p95 - 8.33).abs() < 0.02 && (worst - 25.0).abs() < 0.02, "{p50} {p95} {worst}");
        assert_eq!(on_time, 80.0);
        assert_eq!(cadence(&[5], 8.3, 8.3), (0.0, 0.0, 0.0, 0.0));
    }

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
