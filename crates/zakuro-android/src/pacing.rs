use std::time::{Duration, Instant};
use zakuro_gpu::{CACHE_LOOKS, CACHE_LOOK_NS, COMPILED_PIPELINES, COMPILED_PROGRAMS, COMPILE_WORK, GENERAL_DRAWS, ON_DRAW_COMPILES, ON_DRAW_NS, WAITING_BATCHES};

pub(crate) const SHADER_WAIT_LIMIT: Duration = Duration::from_secs(20);
pub(crate) const SHOW_SHADER_WAIT_AFTER: Duration = Duration::from_millis(300);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ShaderWait {
    Scan,
    Compile { done: usize, total: usize, bar: usize },
    Ready,
    Limit,
    StartNow,
}

#[derive(Default)]
pub(crate) struct ShaderProgress {
    done: usize,
    total: usize,
    bar: usize,
    compiling_since: Option<Duration>,
}

impl ShaderProgress {
    pub fn lasts_long_enough_to_show(&self, held: Duration) -> bool {
        self.compiling_since.is_some_and(|since| held.saturating_sub(since) >= SHOW_SHADER_WAIT_AFTER)
    }

    pub fn update<const N: usize>(&mut self, held: Duration, scanning: bool, skipped: bool, left: [usize; N], queued: [usize; N]) -> ShaderWait {
        let left = left.map(|count| if count > isize::MAX as usize { 0 } else { count });
        if skipped {
            return ShaderWait::StartNow;
        }
        if !scanning && left.iter().all(|&count| count == 0) {
            return ShaderWait::Ready;
        }
        if held >= SHADER_WAIT_LIMIT {
            return ShaderWait::Limit;
        }
        if scanning {
            return ShaderWait::Scan;
        }
        self.compiling_since.get_or_insert(held);
        let done = queued.iter().zip(left).map(|(&total, left)| total.saturating_sub(left)).sum();
        self.done = self.done.max(done);
        self.total = self.total.max(queued.iter().sum()).max(self.done + 1);
        self.bar = self.bar.max(self.done * 1000 / self.total);
        ShaderWait::Compile { done: self.done, total: self.total, bar: self.bar }
    }
}

pub(crate) type CompileWork = [u64; COMPILE_WORK.len()];

pub(crate) fn compile_work() -> CompileWork {
    COMPILE_WORK.each_ref().map(|count| count.load(std::sync::atomic::Ordering::Relaxed))
}

fn work_since(before: &CompileWork, now: &CompileWork) -> CompileWork {
    std::array::from_fn(|slot| now[slot].saturating_sub(before[slot]))
}

fn wait_on_draw(work: &CompileWork) -> Duration {
    Duration::from_nanos(work[ON_DRAW_NS] + work[CACHE_LOOK_NS])
}

fn late_for_shaders(core: Duration, budget: Duration, work: &CompileWork) -> bool {
    core > budget && (wait_on_draw(work) >= core - budget || work[WAITING_BATCHES] > 0)
}

#[derive(Clone, Copy)]
struct CompileTally {
    start: CompileWork,
    late_frames: u32,
    worst_wait: Duration,
}

impl CompileTally {
    fn new(start: CompileWork) -> CompileTally {
        CompileTally { start, late_frames: 0, worst_wait: Duration::ZERO }
    }

    fn add(&mut self, late: bool, wait: Duration) {
        self.late_frames += u32::from(late);
        self.worst_wait = self.worst_wait.max(wait);
    }

    fn fields(&self, now: &CompileWork) -> String {
        let work = work_since(&self.start, now);
        let ms = |ns: u64| ns as f64 / 1e6;
        format!("compiles[pipelines={} programs={} on_draw={} on_draw_ms={:.1} looks={} look_ms={:.1} general_draws={} waiting_batches={} late_frames={} worst_ms={:.1}]",
            work[COMPILED_PIPELINES], work[COMPILED_PROGRAMS], work[ON_DRAW_COMPILES], ms(work[ON_DRAW_NS]), work[CACHE_LOOKS], ms(work[CACHE_LOOK_NS]),
            work[GENERAL_DRAWS], work[WAITING_BATCHES], self.late_frames, self.worst_wait.as_secs_f64() * 1000.0)
    }
}

pub(crate) struct CompileReport {
    window: CompileTally,
    session: CompileTally,
    frames: u32,
}

impl CompileReport {
    const FRAMES_BETWEEN_SESSION_LINES: u32 = 3600;

    pub fn new(now: CompileWork) -> CompileReport {
        CompileReport { window: CompileTally::new(now), session: CompileTally::new(now), frames: 0 }
    }

    pub fn frame(&mut self, before: &CompileWork, now: &CompileWork, core: Duration, budget: Duration) {
        let work = work_since(before, now);
        let (late, wait) = (late_for_shaders(core, budget, &work), wait_on_draw(&work));
        self.window.add(late, wait);
        self.session.add(late, wait);
        self.frames += 1;
    }

    pub fn take_window(&mut self, now: CompileWork) -> String {
        std::mem::replace(&mut self.window, CompileTally::new(now)).fields(&now)
    }

    pub fn session_line_is_due(&self) -> bool {
        self.frames != 0 && self.frames % Self::FRAMES_BETWEEN_SESSION_LINES == 0
    }

    pub fn log_session(&self) {
        log::info!("compiles this session: {}", self.session.fields(&compile_work()));
    }
}

impl Drop for CompileReport {
    fn drop(&mut self) {
        if self.frames != 0 {
            self.log_session();
        }
    }
}

const LOGS_A_SECOND: u32 = 5;

#[derive(Default)]
pub(crate) struct LogBudget {
    since: Option<Instant>,
    used: u32,
}

impl LogBudget {
    pub(crate) fn allows(&mut self, now: Instant) -> bool {
        if self.since.is_none_or(|since| now.saturating_duration_since(since) >= Duration::from_secs(1)) {
            (self.since, self.used) = (Some(now), 0);
        }
        self.used += 1;
        self.used <= LOGS_A_SECOND
    }
}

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

pub(crate) fn hint_target(interval: Duration, frame_time: Duration, tight: bool) -> Duration {
    if interval.is_zero() { frame_time / 4 } else if tight { interval / 4 } else { interval }
}

#[test]
fn hint_target_follows_the_pacing() {
    let frame = Duration::from_micros(16_000);
    assert_eq!(hint_target(frame, frame, false), frame);
    assert_eq!(hint_target(frame / 2, frame, false), frame / 2);
    assert_eq!(hint_target(frame, frame, true), frame / 4);
    assert_eq!(hint_target(Duration::ZERO, frame, false), frame / 4);
    assert_eq!(hint_target(Duration::ZERO, frame, true), frame / 4);
}

pub(crate) fn emulation_rates(cycles: u64, elapsed: Duration, frame_cycles: u64) -> (f64, f64) {
    if elapsed.is_zero() { return (0.0, 0.0); }
    let cycles_per_second = cycles as f64 / elapsed.as_secs_f64();
    (cycles_per_second / frame_cycles as f64, cycles_per_second / 268_111_856.0 * 100.0)
}

#[derive(Default)]
pub(crate) struct SlowWatch {
    calm: Option<Instant>,
    slow: u32,
}

impl SlowWatch {
    pub(crate) fn ignore_until(&mut self, until: Instant) {
        self.calm = self.calm.max(Some(until));
        self.slow = 0;
    }

    pub(crate) fn waits(&self, now: Instant) -> bool {
        self.calm.is_some_and(|calm| now < calm)
    }

    pub(crate) fn drops_to_60(&mut self, start: Instant, elapsed: Duration, setting: i32, compiled: bool, speed: f64) -> bool {
        let play = self.calm.is_none_or(|calm| start >= calm)
            && elapsed < Duration::from_secs(2) && setting == 100 && !compiled;
        self.slow = if play && speed < 95.0 { self.slow + 1 } else { 0 };
        self.slow >= 4
    }
}

pub(crate) fn resolution_hint(slow: &SlowWatch, resolution: u32, adding: bool) -> bool {
    resolution > 1 && !adding && slow.slow >= 5
}

#[test]
fn the_resolution_hint_needs_lasting_slowness_above_1x() {
    let mut slow = SlowWatch::default();
    for n in 1..=5 {
        assert!(!resolution_hint(&slow, 2, false), "after {} windows", n - 1);
        slow.drops_to_60(Instant::now(), Duration::from_secs(1), 100, false, 80.0);
    }
    assert!(resolution_hint(&slow, 2, false));
    assert!(!resolution_hint(&slow, 1, false) && !resolution_hint(&slow, 0, false) && !resolution_hint(&slow, 2, true));
    slow.drops_to_60(Instant::now(), Duration::from_secs(1), 100, false, 99.0);
    assert!(!resolution_hint(&slow, 2, false));
}

pub(crate) fn may_add_pictures(guest_rate: u32, dropped_from_120: bool) -> bool {
    guest_rate == 60 && !dropped_from_120
}

#[derive(Default)]
pub(crate) struct AddedPictures {
    until: Option<Instant>,
    rest: u64,
}

impl AddedPictures {
    pub(crate) fn resting(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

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

#[derive(Default)]
pub(crate) struct LateFrames {
    pub(crate) late: u32,
    pub(crate) longest: u32,
    run: u32,
}

impl LateFrames {
    pub(crate) fn add(&mut self, work: Duration, whole: Duration, frame_time: Duration) {
        let late = work > frame_time || whole > frame_time.mul_f64(1.2);
        self.late += u32::from(late);
        self.run = if late { self.run + 1 } else { 0 };
        self.longest = self.longest.max(self.run);
    }
}

pub(crate) fn catch_up_steps(refill: bool, vsync: bool, panel_outruns_60: bool) -> u32 {
    if refill && vsync && !panel_outruns_60 { 3 } else { 1 }
}

pub(crate) struct PictureRate {
    pub(crate) cap: i32,
    pub(crate) paced: bool,
    pub(crate) speed: i32,
    pub(crate) guest_rate: u32,
    pub(crate) added_or_timed: bool,
}

pub(crate) fn shows_every_other_frame(rate: &PictureRate) -> bool {
    rate.cap == 30 && rate.paced && rate.speed == 100 && rate.guest_rate == 60 && !rate.added_or_timed
}

pub(crate) fn next_picture(due: Instant, shown: Instant, pace: Duration, every_other_frame: bool) -> Instant {
    if every_other_frame {
        shown + pace
    } else {
        (due + pace).max(shown)
    }
}

pub(crate) fn next_deadline(deadline: Instant, now: Instant, step: Duration, debt: u32) -> Instant {
    (deadline + step).max(now.checked_sub(step * debt).unwrap_or(now))
}

pub(crate) fn choose_refresh(offered: &[f32], wanted: Option<f32>, needed: u32) -> Option<f32> {
    let wanted = wanted.filter(|&hz| hz + 2.0 >= needed as f32)?;
    offered.iter().copied().filter(|&hz| (hz - wanted).abs() < 2.0).min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs()))
}

#[derive(Default)]
pub(crate) struct CalmPeriods {
    seen: Option<Instant>,
}

impl CalmPeriods {
    pub(crate) fn begun(&mut self, slow: &SlowWatch, now: Instant) -> Option<Duration> {
        let calm = slow.calm.filter(|_| slow.calm != self.seen);
        self.seen = slow.calm;
        calm.map(|calm| calm.saturating_duration_since(now))
    }
}

pub(crate) struct LockConditions {
    pub(crate) follows_screen: bool,
    pub(crate) speed: i32,
    pub(crate) in_room: bool,
    pub(crate) filming: bool,
    pub(crate) plays_clip: bool,
    pub(crate) generating: bool,
}

impl LockConditions {
    pub(crate) fn allow_lock(&self) -> bool {
        self.follows_screen && self.speed == 100 && !self.in_room && !self.filming && !self.plays_clip && !self.generating
    }
}

pub(crate) fn rates_up_to(offered: &[f32], highest: f32) -> Vec<f32> {
    offered.iter().copied().filter(|&hz| hz < highest + 2.0).collect()
}

#[derive(Default)]
pub(crate) struct RefreshRequest {
    asked: Option<f32>,
    ticks_below: u32,
    told: bool,
}

impl RefreshRequest {
    const PATIENCE: u32 = 300;

    pub(crate) fn asked(&self) -> Option<f32> {
        self.asked
    }

    pub(crate) fn change(&mut self, wanted: f32) -> bool {
        let changed = self.asked != Some(wanted);
        if changed {
            self.asked = Some(wanted);
            self.ticks_below = 0;
        }
        changed
    }

    pub(crate) fn withdraw(&mut self) -> bool {
        self.ticks_below = 0;
        self.asked.take().is_some()
    }

    pub(crate) fn stays_at_60(&mut self, panel_hz: f64) -> bool {
        let refused = self.asked.is_some_and(|hz| hz > 100.0) && (panel_hz - 60.0).abs() < 2.5;
        self.ticks_below = if refused { self.ticks_below + 1 } else { 0 };
        self.ticks_below >= Self::PATIENCE && !std::mem::replace(&mut self.told, true)
    }
}

#[derive(Default)]
pub(crate) struct FastPanel {
    ticks: u32,
    failed: bool,
}

impl FastPanel {
    const SETTLED: u32 = 90;

    pub(crate) fn look(&mut self, panel_hz: f64, chosen: Option<f32>) {
        self.ticks = if (panel_hz - 120.0).abs() >= 2.5 {
            0
        } else if chosen.is_some_and(|hz| hz > 100.0) {
            Self::SETTLED
        } else {
            (self.ticks + 1).min(Self::SETTLED)
        };
    }

    pub(crate) fn fail(&mut self) {
        self.failed = true;
    }

    pub(crate) fn steady(&self) -> bool {
        self.ticks == Self::SETTLED && !self.failed
    }
}

#[derive(Default)]
pub(crate) struct Doubling {
    last: Option<Instant>,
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

    const STALL: Duration = Duration::from_millis(100);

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

pub(crate) fn presents_per_tick(fast: bool, guest_rate: u32, vsync: bool, generating: bool) -> u32 {
    if fast && guest_rate == 60 && vsync && !generating { 2 } else { 1 }
}

pub(crate) fn cadence(shown_at_ns: &[u64], refresh_ms: f64, expected_ms: f64) -> (f64, f64, f64, f64) {
    let mut held: Vec<f64> = shown_at_ns.windows(2).map(|pair| pair[1].saturating_sub(pair[0]) as f64 / 1e6).filter(|&ms| ms > 0.0 && ms < 500.0).collect();
    if held.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    held.sort_by(f64::total_cmp);
    let at = |percent: usize| held[(held.len() - 1) * percent / 100];
    let on_time = held.iter().filter(|&&ms| (ms - expected_ms).abs() <= refresh_ms / 2.0).count();
    (at(50), at(95), at(100), on_time as f64 * 100.0 / held.len() as f64)
}

pub(crate) const PACE_WINDOW: u32 = 120;

pub(crate) fn outruns_60(frames: u32, elapsed: Duration) -> bool {
    frames as f64 > 60.5 * elapsed.as_secs_f64()
}

pub(crate) fn held_at_60(frames: u32, elapsed: Duration) -> bool {
    let fps = frames as f64 / elapsed.as_secs_f64();
    (29.0..31.0).contains(&fps)
}

pub(crate) fn mod_code_note(missing: bool, interpreted_pct: f64) -> bool {
    missing && interpreted_pct >= 5.0
}

pub(crate) fn slow_cores(capacities: &[u32]) -> Vec<usize> {
    let fastest = capacities.iter().copied().max().unwrap_or(0);
    let slow: Vec<usize> = (0..capacities.len()).filter(|&core| capacities[core] * 2 < fastest).collect();
    if capacities.len() - slow.len() < 4 { Vec::new() } else { slow }
}

const HELPERS: usize = 3;

#[derive(Debug, PartialEq)]
pub(crate) struct HelperPlan {
    pub(crate) helpers: usize,
    pub(crate) cores: usize,
    pub(crate) fast: usize,
    pub(crate) judged_by: &'static str,
    pub(crate) helper_cores: Vec<usize>,
}

pub(crate) fn helper_plan(lean: bool, capacities: &[Option<u32>], max_frequencies: &[Option<u32>]) -> HelperPlan {
    let all = |values: &[Option<u32>]| values.iter().copied().collect::<Option<Vec<u32>>>().filter(|values| !values.is_empty());
    let cores = capacities.len();
    let (judged_by, values, slow_below) = if let Some(values) = all(capacities) {
        let fastest = values.iter().copied().max().unwrap_or(0);
        ("capacity", values, fastest.div_ceil(2))
    } else if let Some(values) = all(max_frequencies) {
        let slowest = values.iter().copied().min().unwrap_or(0);
        let mixed = values.iter().any(|&value| value != slowest);
        ("max frequency", values, slowest + u32::from(mixed))
    } else {
        ("core count", vec![0; cores], 0)
    };
    let fast: Vec<usize> = (0..values.len()).filter(|&core| values[core] >= slow_below).collect();
    let helpers = if lean && cores > 0 { fast.len().saturating_sub(1).clamp(1, HELPERS) } else { HELPERS };
    let fastest = values.iter().copied().max().unwrap_or(0);
    let lone = values.iter().filter(|&&value| value == fastest).count() == 1;
    let helper_cores = if lean && lone && fast.len() > HELPERS {
        fast.iter().copied().filter(|&core| values[core] != fastest).collect()
    } else {
        Vec::new()
    };
    HelperPlan { helpers, cores, fast: fast.len(), judged_by, helper_cores }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_slow_device_logs_only_a_few_hitches_a_second() {
        let (mut budget, start) = (super::LogBudget::default(), std::time::Instant::now());
        let allowed = (0..60).filter(|&i| budget.allows(start + std::time::Duration::from_millis(i * 16))).count();
        assert_eq!(allowed, super::LOGS_A_SECOND as usize);
        assert!(budget.allows(start + std::time::Duration::from_secs(1)));
    }

    use super::*;

    const BUDGET: Duration = Duration::from_millis(16);

    fn draw_waits(compile_ms: u64, look_ms: u64, waiting_batches: u64) -> CompileWork {
        let mut work = [0; COMPILE_WORK.len()];
        work[ON_DRAW_NS] = compile_ms * 1_000_000;
        work[CACHE_LOOK_NS] = look_ms * 1_000_000;
        work[WAITING_BATCHES] = waiting_batches;
        work
    }

    #[test]
    fn a_frame_is_late_for_shaders_only_when_they_explain_the_overrun() {
        let late = |core_ms, work| late_for_shaders(Duration::from_millis(core_ms), BUDGET, &work);
        assert!(!late(30, draw_waits(0, 0, 0)), "no compile");
        assert!(!late(30, draw_waits(13, 0, 0)), "shorter than the overrun");
        assert!(late(30, draw_waits(14, 0, 0)), "as long as the overrun");
        assert!(late(30, draw_waits(200, 0, 0)), "longer");
        assert!(late(30, draw_waits(7, 7, 0)), "compile and look together");
        assert!(late(30, draw_waits(0, 0, 1)), "interpreted batch");
        assert!(!late(16, draw_waits(16, 0, 9)), "inside the budget");
    }

    #[test]
    fn scan_and_compile_share_the_wait_limit_and_start_now() {
        let mut progress = ShaderProgress::default();
        let just_before = SHADER_WAIT_LIMIT - Duration::from_millis(1);
        assert_eq!(progress.update(just_before, true, false, [0], [0]), ShaderWait::Scan);
        assert_eq!(progress.update(SHADER_WAIT_LIMIT, true, false, [0], [0]), ShaderWait::Limit);
        assert_eq!(progress.update(SHADER_WAIT_LIMIT, false, false, [1], [1]), ShaderWait::Limit);
        assert_eq!(progress.update(just_before, true, true, [0], [0]), ShaderWait::StartNow);
        assert_eq!(progress.update(just_before, false, true, [1], [1]), ShaderWait::StartNow);
    }

    #[test]
    fn the_loading_screen_waits_for_a_wait_that_lasts() {
        let mut progress = ShaderProgress::default();
        let loaded = Duration::from_secs(2);
        assert!(!progress.lasts_long_enough_to_show(loaded));
        progress.update(loaded, false, false, [1], [1]);
        assert!(!progress.lasts_long_enough_to_show(loaded + SHOW_SHADER_WAIT_AFTER - Duration::from_millis(1)));
        assert!(progress.lasts_long_enough_to_show(loaded + SHOW_SHADER_WAIT_AFTER));
    }

    #[test]
    fn more_work_never_moves_the_shader_bar_backwards() {
        let mut progress = ShaderProgress::default();
        let update = |p: &mut ShaderProgress, left, total| p.update(Duration::ZERO, false, false, left, total);
        assert_eq!(update(&mut progress, [2, 1], [10, 0]), ShaderWait::Compile { done: 8, total: 10, bar: 800 });
        assert_eq!(update(&mut progress, [1, 21], [10, 22]), ShaderWait::Compile { done: 10, total: 32, bar: 800 });
        assert_eq!(update(&mut progress, [0, 2], [10, 22]), ShaderWait::Compile { done: 30, total: 32, bar: 937 });
        assert_eq!(update(&mut progress, [0, 0], [10, 22]), ShaderWait::Ready);
        assert_eq!(update(&mut ShaderProgress::default(), [0, 0], [0, 0]), ShaderWait::Ready);
    }

    #[test]
    fn the_compile_line_counts_its_window_and_the_session_goes_on() {
        let start = [100; COMPILE_WORK.len()];
        let mut report = CompileReport::new(start);
        let after = [101, 102, 101, 20_000_100, 103, 1_500_100, 104, 100];
        report.frame(&start, &after, Duration::from_millis(30), BUDGET);
        let seen = "compiles[pipelines=1 programs=2 on_draw=1 on_draw_ms=20.0 looks=3 look_ms=1.5 general_draws=4 waiting_batches=0 late_frames=1 worst_ms=21.5]";
        assert_eq!(report.take_window(after), seen);
        report.frame(&after, &after, Duration::from_millis(30), BUDGET);
        assert_eq!(report.take_window(after),
            "compiles[pipelines=0 programs=0 on_draw=0 on_draw_ms=0.0 looks=0 look_ms=0.0 general_draws=0 waiting_batches=0 late_frames=0 worst_ms=0.0]");
        assert_eq!(report.session.fields(&after), seen);
    }

    #[test]
    fn the_session_line_comes_every_3600_frames() {
        let still = [0; COMPILE_WORK.len()];
        let mut report = CompileReport::new(still);
        assert!(!report.session_line_is_due());
        let due: Vec<u32> = (1..=7200).filter(|_| {
            report.frame(&still, &still, Duration::ZERO, BUDGET);
            report.session_line_is_due()
        }).collect();
        assert_eq!(due, [3600, 7200]);
    }

    #[test]
    fn the_mod_code_note_needs_missing_code_and_a_measured_share() {
        assert!(mod_code_note(true, 21.0));
        assert!(!mod_code_note(true, 0.02));
        assert!(!mod_code_note(false, 21.0));
    }

    #[test]
    fn the_lock_is_allowed_only_in_plain_play_at_full_speed() {
        let play = || LockConditions { follows_screen: true, speed: 100, in_room: false, filming: false, plays_clip: false, generating: false };
        assert!(play().allow_lock());
        assert!(!LockConditions { follows_screen: false, ..play() }.allow_lock());
        for speed in [0, 50, 99, 101, 200] {
            assert!(!LockConditions { speed, ..play() }.allow_lock(), "{speed}%");
        }
        assert!(!LockConditions { in_room: true, ..play() }.allow_lock());
        assert!(!LockConditions { filming: true, ..play() }.allow_lock());
        assert!(!LockConditions { plays_clip: true, ..play() }.allow_lock());
        assert!(!LockConditions { generating: true, ..play() }.allow_lock());
    }

    #[test]
    fn a_choice_of_60_hides_the_faster_modes() {
        let panel = [60.000004, 90.0, 120.00001];
        assert_eq!(rates_up_to(&panel, 60.0), [60.000004]);
        assert_eq!(rates_up_to(&panel, 120.0), panel);
        assert!(rates_up_to(&[90.0], 60.0).is_empty());
    }

    #[test]
    fn a_refresh_rate_is_requested_once_and_withdrawn_once() {
        let mut request = RefreshRequest::default();
        assert!(!request.withdraw());
        assert!(request.change(120.0) && !request.change(120.0));
        assert!(request.change(60.0) && request.asked() == Some(60.0));
        assert!(request.withdraw() && !request.withdraw());
        assert!(request.asked().is_none() && request.change(60.0));
    }

    #[test]
    fn a_panel_that_stays_at_60_is_told_about_once() {
        let mut request = RefreshRequest::default();
        let told = |request: &mut RefreshRequest, ticks: u32, hz: f64| (0..ticks).filter(|_| request.stays_at_60(hz)).count();
        request.change(60.0);
        assert_eq!(told(&mut request, 1000, 60.23), 0, "60 is what was asked for");
        request.change(120.0);
        assert_eq!(told(&mut request, 200, 60.23), 0, "the panel needs time to change");
        assert_eq!(told(&mut request, 1000, 119.25), 0);
        assert_eq!(told(&mut request, 299, 60.23), 0);
        assert_eq!(told(&mut request, 1000, 60.23), 1);
        request.change(60.0);
        request.change(120.0);
        assert_eq!(told(&mut request, 1000, 60.23), 0);
    }

    #[test]
    fn a_calm_period_restarts_the_lock_once_with_what_is_left_of_it() {
        let now = Instant::now();
        let (mut slow, mut periods) = (SlowWatch::default(), CalmPeriods::default());
        assert_eq!(periods.begun(&slow, now), None);
        slow.ignore_until(now + Duration::from_secs(5));
        assert_eq!(periods.begun(&slow, now + Duration::from_secs(1)), Some(Duration::from_secs(4)));
        assert_eq!(periods.begun(&slow, now + Duration::from_secs(1)), None);
        slow.ignore_until(now + Duration::from_secs(3));
        assert_eq!(periods.begun(&slow, now + Duration::from_secs(3)), None, "still inside the first period");
        slow = SlowWatch::default();
        assert_eq!(periods.begun(&slow, now), None);
        slow.ignore_until(now + Duration::from_secs(15));
        assert_eq!(periods.begun(&slow, now), Some(Duration::from_secs(15)));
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

    const HEAVY: [f64; 5] = [36.0, 12.0, 12.0, 16.0, 19.0];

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
        let benchmark = emulation_rates(zakuro_core::CYCLES_PER_FRAME * u64::from(PACE_WINDOW), now - start, zakuro_core::CYCLES_PER_FRAME).1;
        assert!((87.0..89.0).contains(&speed) && (speed - benchmark).abs() < 0.01 && rest == 60, "{speed} {benchmark} {rest}");
        assert!(!doubling.allowed(now) && doubling.allowed(now + Duration::from_secs(60)));
        let (mut doubling, mut now) = (Doubling::default(), Instant::now());
        let mut late = [16.76; PACE_WINDOW as usize];
        late[110..115].copy_from_slice(&HEAVY);
        assert_eq!(doubled(&mut doubling, &mut now, &late), None);
        assert!(doubled(&mut doubling, &mut now, &HEAVY).is_some());
        let (mut doubling, mut now) = (Doubling::default(), Instant::now());
        for tick in [17.0, 16.76, 17.0] {
            assert_eq!(doubled(&mut doubling, &mut now, &[tick]), None, "{tick}");
        }
        assert!(doubled(&mut doubling, &mut now, &[17.0]).is_some());
    }

    #[test]
    fn full_speed_and_stalls_keep_the_second_present() {
        let (mut doubling, mut now) = (Doubling::default(), Instant::now());
        let mut stall = [16.76; PACE_WINDOW as usize];
        stall[7] = 250.0;
        for ticks in [&[16.76][..], &[8.4, 25.1], &stall, &[150.0]] {
            for _ in 0..3 {
                assert_eq!(doubled(&mut doubling, &mut now, ticks), None);
            }
        }
        assert!(doubled(&mut doubling, &mut now, &HEAVY).is_some());
    }

    #[test]
    fn a_start_or_a_load_does_not_count_against_the_second_present() {
        let cycles = zakuro_core::CYCLES_PER_FRAME;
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
        for speed in [99.7, 99.3, 99.3, 98.0, 99.7] {
            assert_eq!(doubled(&mut doubling, &mut now, &[1671.4 / speed]), None, "{speed}");
        }
        assert_eq!(doubled(&mut doubling, &mut now, &[1671.4 / 98.4]), None);
        assert_eq!(doubled(&mut doubling, &mut now, &HEAVY).map(|(_, rest)| rest), Some(480));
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
        assert!(!after(FastPanel::SETTLED - 1, 119.9, None).steady());
        assert!(after(FastPanel::SETTLED + 5, 119.9, None).steady());
        assert!(after(1, 120.0, Some(120.0)).steady());
        for hz in [60.0, 90.0, 144.0] {
            assert!(!after(500, hz, None).steady() && !after(500, hz, Some(120.0)).steady());
        }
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
    fn a_30_cap_shows_every_other_frame_however_late_a_frame_wakes() {
        let (frame, pace) = (Duration::from_micros(16_713), Duration::from_secs_f64(1.0 / 30.0));
        let start = Instant::now();
        let (mut due, mut shown) = (start, Vec::new());
        for tick in 0..2000u32 {
            let now = start + frame * tick + Duration::from_micros([0, 3000, 500, 2500, 100][tick as usize % 5]);
            if now + frame / 2 >= due {
                shown.push(tick);
                due = next_picture(due, now, pace, true);
            }
        }
        assert!(shown.windows(2).all(|pair| pair[1] - pair[0] == 2));
    }

    #[test]
    fn only_a_paced_30_cap_at_normal_speed_shows_every_other_frame() {
        let rate = |cap, paced, speed, guest_rate, added_or_timed| shows_every_other_frame(&PictureRate { cap, paced, speed, guest_rate, added_or_timed });
        assert!(rate(30, true, 100, 60, false));
        for cap in [0, 20, 29, 31, 40, 60, 120] {
            assert!(!rate(cap, true, 100, 60, false));
        }
        assert!(!rate(30, false, 100, 60, false) && !rate(30, true, 150, 60, false) && !rate(30, true, 100, 120, false) && !rate(30, true, 100, 60, true));
        let start = Instant::now();
        let step = Duration::from_millis(10);
        assert_eq!(next_picture(start, start + step * 3, step, false), start + step * 3);
        assert_eq!(next_picture(start + step * 5, start, step, false), start + step * 6);
    }

    #[test]
    fn slow_cores_are_left_only_where_four_fast_ones_remain() {
        assert_eq!(slow_cores(&[280, 280, 280, 855, 855, 855, 855, 1024]), [0, 1, 2]);
        assert!(slow_cores(&[380, 380, 380, 380, 380, 380, 1024, 1024]).is_empty());
        assert!(slow_cores(&[790, 790, 790, 790, 790, 790, 1024, 1024]).is_empty());
        assert!(slow_cores(&[]).is_empty());
    }

    fn known(values: &[u32]) -> Vec<Option<u32>> {
        values.iter().map(|&value| Some(value)).collect()
    }

    fn layout(clusters: &[(usize, u32)]) -> Vec<u32> {
        clusters.iter().flat_map(|&(count, value)| std::iter::repeat_n(value, count)).collect()
    }

    #[test]
    fn lean_helpers_follow_the_core_layout() {
        type Layout = (&'static str, &'static [(usize, u32)], usize, usize, &'static [usize]);
        let layouts: [Layout; 9] = [
            ("4+4", &[(4, 280), (4, 1024)], 3, 4, &[]),
            ("3+4+1", &[(3, 280), (4, 855), (1, 1024)], 3, 5, &[3, 4, 5, 6]),
            ("3+2+2+1", &[(3, 326), (2, 828), (2, 867), (1, 1024)], 3, 5, &[3, 4, 5, 6]),
            ("4+3+1", &[(4, 380), (3, 870), (1, 1024)], 3, 4, &[4, 5, 6]),
            ("5+2+1", &[(5, 300), (2, 800), (1, 1024)], 2, 3, &[]),
            ("6+2", &[(6, 380), (2, 1024)], 1, 2, &[]),
            ("8 equal", &[(8, 1024)], 3, 8, &[]),
            ("4 small", &[(4, 380)], 3, 4, &[]),
            ("1 core", &[(1, 1024)], 1, 1, &[]),
        ];
        for (name, clusters, helpers, fast, helper_cores) in layouts {
            let values = known(&layout(clusters));
            let lean = helper_plan(true, &values, &[]);
            assert_eq!((lean.helpers, lean.fast, lean.judged_by), (helpers, fast, "capacity"), "{name}");
            assert_eq!(lean.helper_cores, helper_cores, "{name}");
            let off = helper_plan(false, &values, &[]);
            assert_eq!((off.helpers, off.helper_cores.len()), (3, 0), "{name} with the switch off");
        }
    }

    #[test]
    fn unreadable_capacities_fall_back_to_frequencies_then_to_the_count() {
        let plan = |capacities: &[Option<u32>], clusters: &[(usize, u32)]| {
            let plan = helper_plan(true, capacities, &known(&layout(clusters)));
            (plan.helpers, plan.fast, plan.judged_by, plan.helper_cores)
        };
        let unknown = |cores| vec![None; cores];
        let prime = [(3, 2_016_000), (4, 2_803_000), (1, 3_187_000)];
        assert_eq!(plan(&unknown(8), &prime), (3, 5, "max frequency", vec![3, 4, 5, 6]));
        assert_eq!(plan(&unknown(8), &[(6, 1_800_000), (2, 2_400_000)]), (1, 2, "max frequency", vec![]));
        assert_eq!(plan(&unknown(8), &[(8, 2_000_000)]), (3, 8, "max frequency", vec![]));
        let mut partly = known(&[1024; 8]);
        partly[7] = None;
        assert_eq!(plan(&partly, &prime), (3, 5, "max frequency", vec![3, 4, 5, 6]));
        assert_eq!(plan(&unknown(4), &[]), (3, 4, "core count", vec![]));
        assert_eq!(plan(&unknown(2), &[]), (1, 2, "core count", vec![]));
        assert_eq!(plan(&[], &[]), (3, 0, "core count", vec![]));
    }

    #[test]
    fn only_four_slow_seconds_of_play_in_a_row_drop_120_to_60() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut watch = SlowWatch::default();
        let slow = |watch: &mut SlowWatch| watch.drops_to_60(start, second, 100, false, 50.0);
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
        watch.ignore_until(start + second * 5);
        for at in 0..18 {
            assert!(!watch.drops_to_60(start + second * at, second, 100, false, 50.0), "{at}");
        }
        assert!(watch.drops_to_60(start + second * 18, second, 100, false, 50.0));
        watch.ignore_until(start + second * 20);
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

    fn repeats(debt: u32) -> u32 {
        let start = Instant::now();
        let (refresh, step) = (Duration::from_micros(16_667), Duration::from_secs_f64(1.0 / 61.0));
        let (mut now, mut deadline, mut vblank) = (start, start, start + refresh);
        let (mut queued, mut repeated) = (0u32, 0u32);
        for frame in 0..600 {
            now = now.max(deadline) + Duration::from_millis(if frame == 400 || frame == 410 { 60 } else { 5 });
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
