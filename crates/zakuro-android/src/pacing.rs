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

    /// Whether `now` is still in that time.
    pub(crate) fn waits(&self, now: Instant) -> bool {
        self.calm.is_some_and(|calm| now < calm)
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

/// Rests the pictures added between the game's own while they cost it its speed: two slow seconds
/// stop them for 10 s, twice as long each time they fail again within a minute.
#[derive(Default)]
pub(crate) struct AddedPictures {
    until: Option<Instant>,
    rest: u64,
}

impl AddedPictures {
    pub(crate) fn resting(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// Takes one stats window, with the slow ones in a row so far; true when a rest starts.
    pub(crate) fn window(&mut self, now: Instant, adding: bool, slow: &SlowWatch) -> bool {
        if !adding || slow.slow < 2 || self.resting(now) {
            return false;
        }
        let held = self.until.is_none_or(|until| now.saturating_duration_since(until) >= Duration::from_secs(60));
        self.rest = if held { 10 } else { (self.rest * 2).min(160) };
        self.until = Some(now + Duration::from_secs(self.rest));
        true
    }
}

/// The session's late frames, for the log.
#[derive(Default)]
pub(crate) struct LateFrames {
    pub(crate) late: u32,
    pub(crate) longest: u32,
    run: u32,
}

impl LateFrames {
    /// Late: more work than a frame has time for, or a wait for the GPU well past it.
    pub(crate) fn add(&mut self, work: Duration, whole: Duration, frame_time: Duration) {
        let late = work > frame_time || whole > frame_time.mul_f64(1.2);
        self.late += u32::from(late);
        self.run = if late { self.run + 1 } else { 0 };
        self.longest = self.longest.max(self.run);
    }
}

/// How many frames a hitch may be caught up by. More than one only where the display holds the loop
/// back: the pictures then fill its queue again and still go up one a refresh.
pub(crate) fn catch_up_steps(refill: bool, vsync: bool, panel_outruns_60: bool) -> u32 {
    if refill && vsync && !panel_outruns_60 { 3 } else { 1 }
}

/// Keep alternating heavy/cheap guest ticks on the same timeline, with at most `debt` steps of debt.
pub(crate) fn next_deadline(deadline: Instant, now: Instant, step: Duration, debt: u32) -> Instant {
    (deadline + step).max(now.checked_sub(step * debt).unwrap_or(now))
}

/// the panel rate to ask for: the player's choice where the panel offers it. none for Auto, for a
/// panel without it, and for a choice below what the game needs (a 120 FPS patch under 60).
pub(crate) fn choose_refresh(offered: &[f32], wanted: Option<f32>, needed: u32) -> Option<f32> {
    let wanted = wanted.filter(|&hz| hz + 2.0 >= needed as f32)?;
    offered.iter().copied().filter(|&hz| (hz - wanted).abs() < 2.0).min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs()))
}

/// whether the panel runs at 120 Hz, by its measured rate, whatever was asked of it.
#[derive(Default)]
pub(crate) struct FastPanel {
    ticks: u32,
    failed: bool,
}

impl FastPanel {
    /// ticks at 120 Hz before it counts: over a second, as Android may still lower the panel for a
    /// 60 FPS game that just started, and the rate is only asked every 64 presents.
    const SETTLED: u32 = 90;

    /// takes the rate each tick; at once where the player chose 120.
    pub(crate) fn look(&mut self, panel_hz: f64, chosen: Option<f32>) {
        self.ticks = if (panel_hz - 120.0).abs() >= 2.5 {
            0
        } else if chosen.is_some_and(|hz| hz > 100.0) {
            Self::SETTLED
        } else {
            (self.ticks + 1).min(Self::SETTLED)
        };
    }

    /// the game ran at half speed on it: not at 120 whatever it says, for the rest of the session.
    pub(crate) fn fail(&mut self) {
        self.failed = true;
    }

    pub(crate) fn steady(&self) -> bool {
        self.ticks == Self::SETTLED && !self.failed
    }
}

/// Gives up the second present while the game cannot hold its speed with it: both wait for the
/// display, and a heavy game misses refreshes it would make with one. Tries again after a minute,
/// twice as long each time that fails soon.
#[derive(Default)]
pub(crate) struct Doubling {
    last: Option<Instant>,
    /// This window's start, ticks and emulated cycles, and whether it held a stall.
    since: Option<Instant>,
    ticks: u32,
    cycles: u64,
    stalled: bool,
    slow: u32,
    until: Option<Instant>,
    rest: u64,
}

impl Doubling {
    pub(crate) fn allowed(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| now >= until)
    }

    /// A longer tick is a load, a shader compile or a pause, which one present stalls on too. The
    /// second present costs ticks of 33 to 50 ms, with short ones after that make up for a part.
    const STALL: Duration = Duration::from_millis(100);

    /// Takes the end of a tick, whether it presented twice (and counts: not just after a start or a
    /// load, see `SlowWatch::waits`), and what it emulated of a game with
    /// `frame_cycles` a frame. The speed, percent, as the benchmark line has it, and the seconds of
    /// rest when one starts.
    pub(crate) fn tick(&mut self, now: Instant, doubled: bool, cycles: u64, frame_cycles: u64) -> Option<(f64, u64)> {
        if !doubled {
            *self = Self { until: self.until, rest: self.rest, ..Self::default() };
            return None;
        }
        let Some(last) = self.last.replace(now) else {
            self.since = Some(now);
            return None;
        };
        self.stalled |= now.saturating_duration_since(last) > Self::STALL;
        self.cycles += cycles;
        self.ticks += 1;
        if self.ticks < PACE_WINDOW {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.since.replace(now)?);
        let (_, speed) = emulation_rates(std::mem::take(&mut self.cycles), elapsed, frame_cycles);
        self.ticks = 0;
        if std::mem::take(&mut self.stalled) {
            return None;
        }
        // measured: 84 to 93% where two presents cost speed, 99.7% where they do not (a panel at 119.3 Hz)
        let since_retry = self.until.map(|until| now.saturating_duration_since(until));
        self.slow = if speed >= 99.0 { 0 } else if speed < 97.0 { 2 } else { self.slow + 1 };
        if self.slow < 2 {
            return None;
        }
        let held = since_retry.is_none_or(|since| since >= Duration::from_secs(300));
        self.rest = if held { 60 } else { (self.rest * 2).min(480) };
        self.until = Some(now + Duration::from_secs(self.rest));
        Some((speed, self.rest))
    }
}

/// how often each tick's picture is presented: twice for a 60 Hz game on a panel at 120 Hz, so it
/// holds exactly two refreshes. once there leaves the queue empty, and every picture appears as unevenly
/// as its emulation took. frame generation presents on its own.
pub(crate) fn presents_per_tick(fast: bool, guest_rate: u32, vsync: bool, generating: bool) -> u32 {
    if fast && guest_rate == 60 && vsync && !generating { 2 } else { 1 }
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
        assert_eq!(presents_per_tick(true, 60, true, false), 2);
        for (fast, guest, vsync, generating) in [(false, 60, true, false), (true, 120, true, false),
            (true, 60, false, false), (true, 60, true, true)] {
            assert_eq!(presents_per_tick(fast, guest, vsync, generating), 1);
        }
    }

    /// A heavy scene, made to a measured one's speed and longest ticks: a tick that waits for the
    /// display, then short ones that catch up a part. 88% on the whole.
    const HEAVY: [f64; 5] = [36.0, 12.0, 12.0, 16.0, 19.0];

    /// One window of ticks this long, ms, from `now` on; what came of it.
    fn doubled(doubling: &mut Doubling, now: &mut Instant, tick_ms: &[f64]) -> Option<(f64, u64)> {
        let cycles = zakuro_core::CYCLES_PER_FRAME;
        if doubling.last.is_none() {
            doubling.tick(*now, true, cycles, cycles);
        }
        let mut dropped = None;
        for tick in tick_ms.iter().cycle().take(PACE_WINDOW as usize) {
            *now += Duration::from_secs_f64(tick / 1000.0);
            dropped = dropped.or(doubling.tick(*now, true, cycles, cycles));
        }
        dropped
    }

    #[test]
    fn a_game_that_loses_speed_to_the_second_present_gets_one() {
        let (mut doubling, mut now) = (Doubling::default(), Instant::now());
        assert_eq!(doubled(&mut doubling, &mut now, &[16.76]), None);
        let start = now;
        let (speed, rest) = doubled(&mut doubling, &mut now, &HEAVY).unwrap();
        // the same number as the benchmark line's
        let benchmark = emulation_rates(zakuro_core::CYCLES_PER_FRAME * u64::from(PACE_WINDOW), now - start, zakuro_core::CYCLES_PER_FRAME).1;
        assert!((87.0..89.0).contains(&speed) && (speed - benchmark).abs() < 0.01 && rest == 60, "{speed} {benchmark} {rest}");
        assert!(!doubling.allowed(now) && doubling.allowed(now + Duration::from_secs(60)));
        // wherever in a window it begins, the next full one ends it
        let (mut doubling, mut now) = (Doubling::default(), Instant::now());
        let mut late = [16.76; PACE_WINDOW as usize];
        late[110..115].copy_from_slice(&HEAVY);
        assert_eq!(doubled(&mut doubling, &mut now, &late), None);
        assert!(doubled(&mut doubling, &mut now, &HEAVY).is_some());
        // a small loss takes two windows in a row
        let (mut doubling, mut now) = (Doubling::default(), Instant::now());
        for tick in [17.0, 16.76, 17.0] {
            assert_eq!(doubled(&mut doubling, &mut now, &[tick]), None, "{tick}");
        }
        assert!(doubled(&mut doubling, &mut now, &[17.0]).is_some());
    }

    #[test]
    fn full_speed_and_stalls_keep_the_second_present() {
        let (mut doubling, mut now) = (Doubling::default(), Instant::now());
        // a light game on a panel at 119.3 Hz, uneven waits that add up, and a load or a compile
        let mut stall = [16.76; PACE_WINDOW as usize];
        stall[7] = 250.0;
        for ticks in [&[16.76][..], &[8.4, 25.1], &stall, &[150.0]] {
            for _ in 0..3 {
                assert_eq!(doubled(&mut doubling, &mut now, ticks), None);
            }
        }
        // a stall hides its own window only
        assert!(doubled(&mut doubling, &mut now, &HEAVY).is_some());
    }

    #[test]
    fn a_start_or_a_load_does_not_count_against_the_second_present() {
        let cycles = zakuro_core::CYCLES_PER_FRAME;
        // a start, slow for its first seconds as measured, and a state load, which is given less
        for grace in [15, 5] {
            let (mut doubling, mut watch, mut now) = (Doubling::default(), SlowWatch::default(), Instant::now());
            let calm = now + Duration::from_secs(grace);
            watch.ignore_until(calm);
            let mut run = |until: Instant, tick_ms: f64| loop {
                now += Duration::from_secs_f64(tick_ms / 1000.0);
                let dropped = doubling.tick(now, !watch.waits(now), cycles, cycles);
                if dropped.is_some() || now >= until {
                    return dropped.map(|_| now);
                }
            };
            assert_eq!(run(calm, 1671.4 / 91.7), None);
            assert_eq!(run(calm + Duration::from_secs(10), 16.76), None);
            // from then on a loss counts, within two windows
            let dropped = run(calm + Duration::from_secs(20), 19.0).unwrap();
            assert!(dropped - calm < Duration::from_millis(14_600), "{:?}", dropped - calm);
        }
    }

    #[test]
    fn each_retry_that_fails_waits_longer() {
        let (mut doubling, mut now) = (Doubling::default(), Instant::now());
        for wait in [60, 120, 240, 480, 480] {
            assert_eq!(doubled(&mut doubling, &mut now, &HEAVY).map(|(_, rest)| rest), Some(wait));
            now += Duration::from_secs(wait);
            assert!(doubling.allowed(now));
            assert_eq!(doubling.tick(now, false, 0, 1), None);
        }
        // one window a little slow after a retry, as measured (98.0%; those around it are made up)
        for speed in [99.7, 99.3, 99.3, 98.0, 99.7] {
            assert_eq!(doubled(&mut doubling, &mut now, &[1671.4 / speed]), None, "{speed}");
        }
        // another one, where the scene does turn heavy
        assert_eq!(doubled(&mut doubling, &mut now, &[1671.4 / 98.4]), None);
        assert_eq!(doubled(&mut doubling, &mut now, &HEAVY).map(|(_, rest)| rest), Some(480));
        // held for five minutes: the next one starts over
        now += Duration::from_secs(480 + 300);
        doubling.tick(now, false, 0, 1);
        assert_eq!(doubled(&mut doubling, &mut now, &HEAVY).map(|(_, rest)| rest), Some(60));
    }

    #[test]
    fn the_panel_counts_as_120_by_its_measured_rate() {
        let after = |ticks: u32, hz: f64, chosen: Option<f32>| {
            let mut panel = FastPanel::default();
            (0..ticks).for_each(|_| panel.look(hz, chosen));
            panel
        };
        // Auto, once Android left it there; at once where the player chose it
        assert!(!after(FastPanel::SETTLED - 1, 119.9, None).steady());
        assert!(after(FastPanel::SETTLED + 5, 119.9, None).steady());
        assert!(after(1, 120.0, Some(120.0)).steady());
        for hz in [60.0, 90.0, 144.0] {
            assert!(!after(500, hz, None).steady() && !after(500, hz, Some(120.0)).steady());
        }
        // a drop to 60 ends it at the next tick, and it may come back
        let mut panel = after(200, 120.0, None);
        panel.look(60.0, None);
        assert!(!panel.steady());
        (0..FastPanel::SETTLED).for_each(|_| panel.look(120.0, None));
        assert!(panel.steady());
        panel.fail();
        panel.look(120.0, Some(120.0));
        assert!(!panel.steady());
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
        let after_heavy = next_deadline(start, start + Duration::from_millis(20), step, 1);
        assert_eq!(after_heavy, start + step);
        let after_cheap = next_deadline(after_heavy, start + Duration::from_millis(21), step, 1);
        assert_eq!(after_cheap, start + step * 2);
    }

    #[test]
    fn long_pause_keeps_at_most_one_step_of_debt() {
        let start = Instant::now();
        let step = Duration::from_millis(16);
        let now = start + Duration::from_secs(10);
        assert_eq!(next_deadline(start, now, step, 1), now - step);
        assert_eq!(next_deadline(start, now, step, 3), now - step * 3);
    }

    #[test]
    fn light_non_fifo_frames_keep_the_configured_interval() {
        let start = Instant::now();
        let step = Duration::from_millis(20);
        let first = next_deadline(start, start + Duration::from_millis(2), step, 1);
        let second = next_deadline(first, first + Duration::from_millis(2), step, 1);
        assert_eq!(first, start + step);
        assert_eq!(second, start + step * 2);
    }

    #[test]
    fn catching_up_further_needs_the_display_to_hold_the_loop_back() {
        assert_eq!(catch_up_steps(true, true, false), 3);
        assert_eq!(catch_up_steps(false, true, false), 1, "off");
        assert_eq!(catch_up_steps(true, false, false), 1, "a timer would show the frames in a burst");
        assert_eq!(catch_up_steps(true, true, true), 1, "so would a 120 Hz panel");
    }

    /// A 60 Hz display with four images, 5 ms frames and two 60 ms ones: how many refreshes
    /// repeat a picture.
    fn repeats(debt: u32) -> u32 {
        let start = Instant::now();
        let (refresh, step) = (Duration::from_micros(16_667), Duration::from_secs_f64(1.0 / 61.0));
        let (mut now, mut deadline, mut vblank) = (start, start, start + refresh);
        let (mut queued, mut repeated) = (0u32, 0u32);
        for frame in 0..600 {
            now = now.max(deadline) + Duration::from_millis(if frame == 400 || frame == 410 { 60 } else { 5 });
            // one image is on screen, so a fourth picture waits for the next refresh
            while vblank <= now || queued == 3 {
                now = now.max(vblank);
                vblank += refresh;
                repeated += u32::from(queued == 0 && frame >= 400);
                queued = queued.saturating_sub(1);
            }
            queued += 1;
            deadline = next_deadline(deadline, now, step, debt);
        }
        repeated
    }

    #[test]
    fn a_refilled_queue_hides_more_of_the_next_hitch() {
        assert!(repeats(3) < repeats(1), "{} and {}", repeats(3), repeats(1));
    }

    #[test]
    fn added_pictures_rest_only_while_they_cost_speed() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let slow = |windows| SlowWatch { calm: None, slow: windows };
        let mut added = AddedPictures::default();
        assert!(!added.window(at(1), true, &slow(1)), "one slow second is a hitch");
        assert!(!added.window(at(2), false, &slow(9)), "nothing is added");
        assert!(added.window(at(2), true, &slow(2)));
        assert!(added.resting(at(11)) && !added.resting(at(12)));
        assert!(added.window(at(14), true, &slow(2)), "failed again at once");
        assert!(added.resting(at(33)) && !added.resting(at(34)), "so it rests twice as long");
        assert!(added.window(at(100), true, &slow(2)), "held for a minute");
        assert!(added.resting(at(109)) && !added.resting(at(110)));
    }

    #[test]
    fn late_frames_count_work_and_waits_and_their_longest_run() {
        let ms = Duration::from_millis;
        let mut frames = LateFrames::default();
        for (work, whole) in [(5, 16), (17, 17), (6, 25), (5, 16), (40, 41)] {
            frames.add(ms(work), ms(whole), ms(16));
        }
        assert_eq!((frames.late, frames.longest), (3, 2));
    }
}
