use std::time::{Duration, Instant};

pub const ENGAGE: f64 = 0.010;
pub const RELEASE: f64 = 0.0125;

const SAME_MODE: f64 = 0.02;
const HIGHEST_WANTED_HZ: f64 = 122.0;
const CLEAN_INTERVALS: u32 = 120;
const LONGEST_CLEAN_REFRESHES: f64 = 4.0;
const CLEAN_TOLERANCE: f64 = 0.1;
const MEASURE_BLEND: f64 = 0.25;
const PAUSE_NS: u64 = 500_000_000;
const SETTLED_TICKS: u32 = 90;
const SPEED_WINDOW_TICKS: u32 = 120;
const STALL: Duration = Duration::from_millis(100);
const START_GRACE: Duration = Duration::from_secs(15);
const GOOD_PLAY: Duration = Duration::from_secs(300);
const SHORTEST_REST_S: u64 = 60;
const LONGEST_REST_S: u64 = 480;
const TOO_MANY_SKIPPED: f64 = 0.05;
const HALF_SPEED_TOLERANCE: f64 = 0.01;
const CEILING_MARGIN: f64 = 1.015;
const PACE_LIMIT: f64 = 0.015;
const PACE_STEP: f64 = 0.0001;

fn mismatch(panel_hz: f64, console_hz: f64, presents: u32) -> f64 {
    (panel_hz / (f64::from(presents) * console_hz) - 1.0).abs()
}

fn same_mode(a: f64, b: f64) -> bool {
    (a / b - 1.0).abs() < SAME_MODE
}

pub fn presents_for(panel_hz: f64, console_hz: f64) -> Option<u32> {
    [1, 2].into_iter().find(|&presents| mismatch(panel_hz, console_hz, presents) <= ENGAGE)
}

pub fn wanted_refresh(offered: &[f32], console_hz: f64) -> Option<f32> {
    offered
        .iter()
        .copied()
        .filter(|&hz| f64::from(hz) <= HIGHEST_WANTED_HZ && presents_for(f64::from(hz), console_hz).is_some())
        .max_by(f32::total_cmp)
}

#[derive(Debug, Clone, Default)]
pub struct RefreshClock {
    nominal: Option<f64>,
    measured: Option<f64>,
    last_ns: Option<u64>,
    clean: u32,
    refreshes: f64,
    span_ns: f64,
}

impl RefreshClock {
    pub fn nominal(&mut self, hz: f64) {
        let usable = hz.is_finite() && hz > 0.0;
        if usable && !self.nominal.is_some_and(|known| same_mode(known, hz)) {
            *self = Self { nominal: Some(hz), ..Self::default() };
        }
    }

    pub fn hz(&self) -> Option<f64> {
        self.measured.or(self.nominal)
    }

    pub fn shown(&mut self, at_ns: u64) {
        let Some(hz) = self.hz() else { return };
        let Some(last_ns) = self.last_ns else {
            self.last_ns = Some(at_ns);
            return;
        };
        if at_ns <= last_ns {
            return;
        }
        self.last_ns = Some(at_ns);
        let elapsed_ns = (at_ns - last_ns) as f64;
        let periods = elapsed_ns * hz / 1e9;
        let refreshes = periods.round();
        let clean = (1.0..=LONGEST_CLEAN_REFRESHES).contains(&refreshes) && (periods - refreshes).abs() <= CLEAN_TOLERANCE;
        if !clean {
            return;
        }
        self.clean += 1;
        self.refreshes += refreshes;
        self.span_ns += elapsed_ns;
        if self.clean == CLEAN_INTERVALS {
            let latest = self.refreshes * 1e9 / self.span_ns;
            self.measured = Some(self.measured.map_or(latest, |before| before + (latest - before) * MEASURE_BLEND));
            (self.clean, self.refreshes, self.span_ns) = (0, 0.0, 0.0);
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Held {
    pub shown: u32,
    pub repeated: u32,
    pub dropped: u32,
}

#[derive(Debug, Clone, Copy)]
struct ShownPresent {
    id: u32,
    at_ns: u64,
    panel_hz: f64,
    wanted: u32,
}

#[derive(Debug, Clone, Default)]
pub struct HeldPictures {
    last: Option<ShownPresent>,
    counts: Held,
}

impl HeldPictures {
    pub fn shown(&mut self, id: u32, at_ns: u64, panel_hz: f64, wanted: u32) {
        if at_ns == 0 {
            return;
        }
        let present = ShownPresent { id, at_ns, panel_hz, wanted };
        let Some(last) = self.last.replace(present) else {
            self.counts.shown += 1;
            return;
        };
        let presents = id.wrapping_sub(last.id);
        if presents == 0 {
            self.last = Some(last);
            return;
        }
        let elapsed_ns = at_ns.saturating_sub(last.at_ns);
        let continues = at_ns >= last.at_ns && elapsed_ns < PAUSE_NS && same_mode(panel_hz, last.panel_hz);
        let refreshes = (elapsed_ns as f64 * panel_hz / 1e9).round() as u32;
        if !continues || presents > 2 * refreshes + CLEAN_INTERVALS {
            self.counts.shown += 1;
            return;
        }
        let wanted_refreshes = last.wanted.saturating_add((presents - 1).saturating_mul(wanted));
        self.counts.shown += presents.min(refreshes);
        self.counts.repeated += refreshes.saturating_sub(wanted_refreshes);
        self.counts.dropped += presents.saturating_sub(refreshes);
    }

    pub fn take(&mut self) -> Held {
        std::mem::take(&mut self.counts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockStep {
    Off,
    Normal,
    Deep,
    Rest,
}

impl std::fmt::Display for LockStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Normal => "normal",
            Self::Deep => "deep",
            Self::Rest => "rest",
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LockInput {
    pub now: Instant,
    pub allowed: bool,
    pub panel_hz: Option<f64>,
    pub console_hz: f64,
    pub engine_tick_hz: f64,
    pub emulated: Duration,
    pub skipped: bool,
    pub can_deepen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LockPlan {
    pub step: LockStep,
    pub presents: u32,
    pub ceiling: Duration,
    pub sound_pace: f64,
    pub ask_hz: Option<f32>,
}

#[derive(Debug, Default)]
struct SpeedWindow {
    last: Option<Instant>,
    since: Option<Instant>,
    ticks: u32,
    skipped: u32,
    emulated: Duration,
    stalled: bool,
    quiet: bool,
    slow_windows: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Verdict {
    Holds,
    TooSlow,
    PanelIsHalfAsFast,
}

impl SpeedWindow {
    fn tick(&mut self, input: &LockInput, locked_speed: f64, quiet: bool) -> Verdict {
        let Some(last) = self.last.replace(input.now) else {
            self.since = Some(input.now);
            return Verdict::Holds;
        };
        self.stalled |= input.now.saturating_duration_since(last) > STALL;
        self.quiet |= quiet;
        self.emulated += input.emulated;
        self.skipped += u32::from(input.skipped);
        self.ticks += 1;
        if self.ticks < SPEED_WINDOW_TICKS {
            return Verdict::Holds;
        }
        let window = std::mem::replace(self, Self { last: Some(input.now), since: Some(input.now), slow_windows: self.slow_windows, ..Self::default() });
        if window.stalled {
            return Verdict::Holds;
        }
        let elapsed = window.since.map_or(Duration::ZERO, |since| input.now.saturating_duration_since(since));
        let speed = window.emulated.as_secs_f64() / (elapsed.as_secs_f64() * locked_speed);
        if (speed - 0.5).abs() <= HALF_SPEED_TOLERANCE {
            return Verdict::PanelIsHalfAsFast;
        }
        if window.quiet {
            return Verdict::Holds;
        }
        let too_many_skipped = f64::from(window.skipped) > TOO_MANY_SKIPPED * f64::from(window.ticks);
        self.slow_windows = if too_many_skipped || speed < 0.97 {
            2
        } else if speed < 0.99 {
            self.slow_windows + 1
        } else {
            0
        };
        if self.slow_windows >= 2 { Verdict::TooSlow } else { Verdict::Holds }
    }
}

#[derive(Debug, Default)]
pub struct DisplayLock {
    presents: Option<u32>,
    remembered_hz: Option<f64>,
    candidate: Option<u32>,
    candidate_ticks: u32,
    deepened: bool,
    rest_until: Option<Instant>,
    rest_s: u64,
    quiet_until: Option<Instant>,
    window: SpeedWindow,
    pace_shift: f64,
}

impl DisplayLock {
    pub fn restart(&mut self, now: Instant, grace: Duration) {
        self.quiet_until = self.quiet_until.max(Some(now + grace));
        self.window = SpeedWindow::default();
    }

    pub fn tick(&mut self, input: &LockInput) -> LockPlan {
        let quiet_until = *self.quiet_until.get_or_insert(input.now + START_GRACE);
        if input.allowed {
            self.follow_panel(input);
            self.judge_speed(input, input.now < quiet_until);
        } else {
            self.unlock();
        }
        self.plan(input)
    }

    fn resting(&self, now: Instant) -> bool {
        self.rest_until.is_some_and(|until| now < until)
    }

    fn unlock(&mut self) {
        self.presents = None;
        self.candidate = None;
        self.candidate_ticks = 0;
        self.window = SpeedWindow::default();
    }

    fn follow_panel(&mut self, input: &LockInput) {
        let resting = self.resting(input.now);
        let most_presents = if resting { 1 } else { 2 };
        if let Some(presents) = self.presents {
            let holds = presents <= most_presents
                && input.panel_hz.is_some_and(|hz| mismatch(hz, input.console_hz, presents) <= RELEASE);
            if holds {
                return;
            }
            self.unlock();
            self.remembered_hz = None;
        }
        let fitting = input.panel_hz.and_then(|hz| Some((hz, presents_for(hz, input.console_hz)?)));
        let Some((hz, presents)) = fitting.filter(|&(_, presents)| presents <= most_presents) else {
            self.unlock();
            return;
        };
        self.candidate_ticks = if self.candidate.replace(presents) == Some(presents) { self.candidate_ticks + 1 } else { 1 };
        let expected = same_mode(hz, f64::from(asked_refresh(input.console_hz, resting)))
            || self.remembered_hz.is_some_and(|remembered| same_mode(hz, remembered));
        if expected || self.candidate_ticks >= SETTLED_TICKS {
            self.unlock();
            self.presents = Some(presents);
            self.remembered_hz = Some(hz);
        }
    }

    fn judge_speed(&mut self, input: &LockInput, quiet: bool) {
        let Some(locked_speed) = self.locked_speed(input).filter(|_| self.presents == Some(2)) else { return };
        match self.window.tick(input, locked_speed, quiet) {
            Verdict::Holds => {}
            Verdict::TooSlow if input.can_deepen && !self.deepened => {
                self.deepened = true;
                self.window = SpeedWindow::default();
            }
            Verdict::TooSlow | Verdict::PanelIsHalfAsFast => self.rest(input.now),
        }
    }

    fn rest(&mut self, now: Instant) {
        let played_well = self.rest_until.is_none_or(|until| now.saturating_duration_since(until) >= GOOD_PLAY);
        self.rest_s = if played_well { SHORTEST_REST_S } else { (self.rest_s * 2).min(LONGEST_REST_S) };
        self.rest_until = Some(now + Duration::from_secs(self.rest_s));
        self.unlock();
        self.remembered_hz = None;
    }

    fn locked_speed(&self, input: &LockInput) -> Option<f64> {
        Some(input.panel_hz? / (f64::from(self.presents?) * input.engine_tick_hz))
    }

    fn plan(&mut self, input: &LockInput) -> LockPlan {
        let resting = self.resting(input.now);
        let step = match self.presents {
            _ if !input.allowed => LockStep::Off,
            _ if resting => LockStep::Rest,
            Some(_) if self.deepened => LockStep::Deep,
            Some(_) => LockStep::Normal,
            None => LockStep::Off,
        };
        let locked_speed = self.locked_speed(input);
        let shift = locked_speed.map_or(0.0, |speed| (speed - 1.0).clamp(-PACE_LIMIT, PACE_LIMIT));
        self.pace_shift += (shift - self.pace_shift).clamp(-PACE_STEP, PACE_STEP);
        let tick_hz = input.engine_tick_hz.max(1.0);
        let fastest_hz = locked_speed.map_or(tick_hz, |speed| tick_hz * speed * CEILING_MARGIN);
        LockPlan {
            step,
            presents: self.presents.unwrap_or(0),
            ceiling: Duration::from_secs_f64(1.0 / fastest_hz),
            sound_pace: 1.0 + self.pace_shift,
            ask_hz: input.allowed.then(|| asked_refresh(input.console_hz, resting)),
        }
    }
}

fn asked_refresh(console_hz: f64, resting: bool) -> f32 {
    let one_present = (console_hz / 10.0).round() * 10.0;
    let two_presents = one_present * 2.0;
    let asked = if resting || two_presents > HIGHEST_WANTED_HZ { one_present } else { two_presents };
    asked as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const CONSOLE_HZ: f64 = 268_111_856.0 / 4_481_136.0;
    const CONSOLE_SAMPLES_PER_S: f64 = 32_728.0;
    const SOUND_TARGET: f64 = 4096.0;
    const SECOND: u64 = 1_000_000_000;

    fn ns(seconds: f64) -> u64 {
        (seconds * 1e9).round() as u64
    }

    #[derive(Clone, Copy)]
    struct Mode {
        nominal: f64,
        panel: f64,
        compositor: f64,
    }

    fn mode(nominal: f64, panel: f64, compositor: f64) -> Mode {
        Mode { nominal, panel, compositor }
    }

    struct Sound {
        queued: f64,
        trim: f64,
        clock_error: f64,
        paces: (f64, f64),
        fills: (f64, f64),
    }

    impl Sound {
        fn play(&mut self, elapsed_s: f64, pace: f64, settled: bool) {
            let fill = ((self.queued - SOUND_TARGET) / SOUND_TARGET).clamp(-1.0, 1.0);
            self.trim = (self.trim + fill * 0.00003).clamp(-0.005, 0.005);
            let rate = pace * (1.0 + 0.005 * fill + self.trim);
            self.queued -= elapsed_s * CONSOLE_SAMPLES_PER_S * rate * (1.0 + self.clock_error);
            self.queued += CONSOLE_SAMPLES_PER_S / CONSOLE_HZ;
            self.paces = (self.paces.0.min(pace), self.paces.1.max(pace));
            if settled {
                self.fills = (self.fills.0.min(self.queued), self.fills.1.max(self.queued));
            }
        }
    }

    struct World {
        epoch: Instant,
        now: u64,
        modes: Vec<Mode>,
        mode: usize,
        obeys: bool,
        next_refresh: u64,
        next_latch: u64,
        waiting: VecDeque<u32>,
        latched: Option<u32>,
        next_id: u32,
        random: u32,
        deadline: u64,
        clock: RefreshClock,
        held: HeldPictures,
        lock: DisplayLock,
        plan: LockPlan,
        repeats: Vec<u64>,
        steps: Vec<(u64, LockStep)>,
        sound: Sound,
        allowed: bool,
        can_deepen: bool,
    }

    impl World {
        fn new(modes: &[Mode], allowed: bool) -> Self {
            let mut clock = RefreshClock::default();
            clock.nominal(modes[0].nominal);
            let period = ns(1.0 / modes[0].panel);
            Self {
                epoch: Instant::now(),
                now: 0,
                modes: modes.to_vec(),
                mode: 0,
                obeys: true,
                next_refresh: period,
                next_latch: period / 2,
                waiting: VecDeque::new(),
                latched: None,
                next_id: 0,
                random: 1,
                deadline: 0,
                clock,
                held: HeldPictures::default(),
                lock: DisplayLock::default(),
                plan: LockPlan { step: LockStep::Off, presents: 0, ceiling: Duration::ZERO, sound_pace: 1.0, ask_hz: None },
                repeats: Vec::new(),
                steps: Vec::new(),
                sound: Sound { queued: SOUND_TARGET, trim: 0.0, clock_error: 0.0, paces: (1.0, 1.0), fills: (SOUND_TARGET, SOUND_TARGET) },
                allowed,
                can_deepen: true,
            }
        }

        fn random_below(&mut self, limit: u64) -> u64 {
            self.random = self.random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            u64::from(self.random >> 8) % limit
        }

        fn switch_mode(&mut self, mode: usize) {
            if self.mode != mode {
                self.mode = mode;
                self.clock.nominal(self.modes[mode].nominal);
            }
        }

        fn next_event(&mut self) {
            let Mode { panel, compositor, .. } = self.modes[self.mode];
            if self.next_latch <= self.next_refresh {
                self.now = self.now.max(self.next_latch);
                self.next_latch += ns(1.0 / compositor);
                if self.latched.is_none() {
                    self.latched = self.waiting.pop_front();
                }
                return;
            }
            let at = self.next_refresh;
            self.now = self.now.max(at);
            self.next_refresh += ns(1.0 / panel);
            match self.latched.take() {
                Some(id) => {
                    let reported = at + self.random_below(100_000);
                    self.clock.shown(reported);
                    self.held.shown(id, reported, self.clock.hz().unwrap(), 1);
                }
                None if self.next_id > 0 => self.repeats.push(at),
                None => {}
            }
        }

        fn run_until(&mut self, at: u64) {
            while self.next_latch.min(self.next_refresh) <= at {
                self.next_event();
            }
            self.now = self.now.max(at);
        }

        fn present(&mut self) {
            let (images, frames_in_flight) = if self.plan.step == LockStep::Deep { (6, 3) } else { (4, 2) };
            let room = images.min(frames_in_flight * self.plan.presents.max(1) as usize);
            while self.waiting.len() + usize::from(self.latched.is_some()) >= room {
                self.next_event();
            }
            self.waiting.push_back(self.next_id);
            self.next_id = self.next_id.wrapping_add(1);
        }

        fn tick(&mut self, work: u64) {
            let began = self.now;
            self.run_until(self.now + work);
            for _ in 0..self.plan.presents.max(1) {
                self.present();
            }
            let (step, debt) = if self.plan.presents == 0 { (SECOND / 60, 1) } else { (self.plan.ceiling.as_nanos() as u64, 3) };
            self.deadline = (self.deadline + step).max(self.now.saturating_sub(step * debt));
            self.run_until(self.deadline);
            let elapsed_s = (self.now - began) as f64 / 1e9;
            self.sound.play(elapsed_s, self.plan.sound_pace, self.now > 30 * SECOND);
            self.plan = self.lock.tick(&LockInput {
                now: self.epoch + Duration::from_nanos(self.now),
                allowed: self.allowed,
                panel_hz: self.clock.hz(),
                console_hz: CONSOLE_HZ,
                engine_tick_hz: CONSOLE_HZ,
                emulated: Duration::from_secs_f64(1.0 / CONSOLE_HZ),
                skipped: false,
                can_deepen: self.can_deepen,
            });
            if self.steps.last().map(|&(_, step)| step) != Some(self.plan.step) {
                self.steps.push((self.now, self.plan.step));
            }
            if let Some(asked) = self.plan.ask_hz.filter(|_| self.obeys) {
                if let Some(mode) = self.modes.iter().position(|mode| same_mode(mode.nominal, f64::from(asked))) {
                    self.switch_mode(mode);
                }
            }
        }

        fn light_work(&mut self) -> u64 {
            5_000_000 + self.random_below(4_000_000)
        }

        fn play(&mut self, seconds: u64) {
            let end = self.now + seconds * SECOND;
            while self.now < end {
                let work = self.light_work();
                self.tick(work);
            }
        }

        fn play_slowly(&mut self, seconds: u64, work_ms: f64) {
            let end = self.now + seconds * SECOND;
            while self.now < end {
                self.tick(ns(work_ms / 1000.0));
            }
        }

        fn forget_the_start(&mut self) {
            self.play(5);
            self.repeats.clear();
            self.held.take();
        }
    }

    fn repeats_per_minute(world: &mut World) -> f64 {
        world.forget_the_start();
        world.play(600);
        let counted = world.held.take();
        assert!(counted.repeated.abs_diff(world.repeats.len() as u32) <= 1, "{counted:?} {}", world.repeats.len());
        assert_eq!(counted.dropped, 0);
        world.repeats.len() as f64 / 10.0
    }

    #[test]
    fn todays_timer_repeats_a_picture_every_few_seconds() {
        let mut world = World::new(&[mode(60.0, 60.23, 60.23)], false);
        let repeats = repeats_per_minute(&mut world);
        println!("timer, panel 60.23: {repeats} repeats a minute");
        assert!((13.0..=15.0).contains(&repeats), "{repeats}");
        assert_eq!(world.plan.step, LockStep::Off);
    }

    #[test]
    fn a_locked_game_repeats_nothing() {
        for (nominal, panel, compositor, presents) in
            [(60.0, 60.23, 60.23, 1), (60.0, 59.94, 59.94, 1), (120.0, 119.25, 119.25, 2), (120.0, 120.46, 120.46, 2), (120.0, 119.25, 120.0, 2)]
        {
            let mut world = World::new(&[mode(nominal, panel, compositor)], true);
            let repeats = repeats_per_minute(&mut world);
            println!("locked, panel {panel}, compositor {compositor}: {repeats} repeats a minute, pace {:.5}", world.plan.sound_pace);
            assert_eq!(repeats, 0.0, "{panel} {compositor}");
            assert_eq!((world.plan.step, world.plan.presents), (LockStep::Normal, presents));
            assert!((world.clock.hz().unwrap() / panel - 1.0).abs() < 0.0001);
            assert!((world.plan.sound_pace - panel / (f64::from(presents) * CONSOLE_HZ)).abs() < 0.0001);
        }
    }

    #[test]
    fn a_compositor_slower_than_the_panel_still_repeats() {
        let mut world = World::new(&[mode(60.0, 60.23, 60.0)], true);
        let repeats = repeats_per_minute(&mut world);
        println!("locked, panel 60.23, compositor 60.00: {repeats} repeats a minute");
        assert!((13.0..=15.0).contains(&repeats), "{repeats}");
        assert_eq!(world.plan.step, LockStep::Normal);
    }

    #[test]
    fn the_sound_queue_stays_near_its_target() {
        for (nominal, panel) in [(60.0, 60.23), (60.0, 59.94), (120.0, 119.25), (120.0, 120.46)] {
            for clock_error in [-0.0002, 0.0002] {
                let mut world = World::new(&[mode(nominal, panel, panel)], true);
                world.sound.clock_error = clock_error;
                world.play(600);
                let (low, high) = world.sound.fills;
                println!("panel {panel}, output off by {clock_error}: {:.0} to {:.0} ms", low / 32.728, high / 32.728);
                assert!(low >= SOUND_TARGET * 0.5 && high <= SOUND_TARGET * 1.5, "{panel} {clock_error}: {low} {high}");
                assert!(world.sound.paces.0 >= 0.985 && world.sound.paces.1 <= 1.015);
            }
        }
    }

    fn repeats_with_stalls(deep: bool) -> usize {
        let mut world = World::new(&[mode(120.0, 119.25, 120.0)], true);
        world.lock.deepened = deep;
        world.forget_the_start();
        let mut worst = 0;
        for _ in 0..30 {
            world.play(10);
            world.repeats.clear();
            world.tick(40_000_000);
            world.play(5);
            worst = worst.max(world.repeats.len());
        }
        assert_eq!(world.plan.step, if deep { LockStep::Deep } else { LockStep::Normal });
        worst
    }

    #[test]
    fn a_deep_queue_hides_a_40_ms_stall() {
        let (normal, deep) = (repeats_with_stalls(false), repeats_with_stalls(true));
        println!("40 ms stall at 119.25: {normal} repeats normal, {deep} deep");
        assert_eq!((normal, deep), (1, 0));
    }

    fn both_modes() -> [Mode; 2] {
        [mode(120.0, 119.25, 120.0), mode(60.0, 60.23, 60.23)]
    }

    #[test]
    fn a_game_too_slow_for_the_lock_goes_deep_then_rests() {
        let mut world = World::new(&both_modes(), true);
        world.play_slowly(1200, 19.0);
        println!("too slow: {:?}", world.steps.iter().map(|&(at, step)| (at / SECOND, step)).collect::<Vec<_>>());
        let order: Vec<_> = world.steps.iter().map(|&(_, step)| step).collect();
        assert_eq!(order[..3], [LockStep::Normal, LockStep::Deep, LockStep::Rest]);
        assert!(world.steps[1].0 >= 15 * SECOND);
        let rests: Vec<u64> = world.steps.iter().filter(|(_, step)| *step == LockStep::Rest).map(|&(at, _)| at).collect();
        let gaps: Vec<u64> = rests.windows(2).map(|pair| (pair[1] - pair[0]) / SECOND).collect();
        assert!(gaps.len() == 4 && gaps.iter().zip([60, 120, 240, 480]).all(|(gap, rest)| gap.abs_diff(rest) <= 6), "{gaps:?}");
        for rest in rests {
            let changes = world.steps.iter().filter(|&&(at, _)| at > rest && at < rest + 60 * SECOND).count();
            assert!(changes <= 1, "{changes} changes in the minute after {}", rest / SECOND);
        }
    }

    #[test]
    fn a_rest_plays_locked_at_60_and_ends_when_the_game_recovers() {
        let mut world = World::new(&both_modes(), true);
        world.can_deepen = false;
        world.play_slowly(20, 19.0);
        assert_eq!((world.plan.step, world.plan.presents, world.plan.ask_hz), (LockStep::Rest, 1, Some(60.0)));
        world.play(62);
        assert_eq!((world.plan.step, world.plan.presents, world.plan.ask_hz), (LockStep::Normal, 2, Some(120.0)));
        world.play(400);
        assert_eq!(world.lock.rest_s, 60);
        world.play_slowly(5, 19.0);
        assert_eq!((world.plan.step, world.lock.rest_s), (LockStep::Rest, 60));
    }

    #[test]
    fn a_rest_on_a_panel_kept_at_120_uses_the_old_timer() {
        let mut world = World::new(&both_modes(), true);
        (world.obeys, world.can_deepen) = (false, false);
        world.play_slowly(20, 19.0);
        world.play(2);
        assert_eq!((world.plan.step, world.plan.presents), (LockStep::Rest, 0));
        assert_eq!(world.plan.sound_pace, 1.0);
    }

    #[test]
    fn a_panel_that_only_claims_120_is_noticed_in_seconds() {
        let mut world = World::new(&[mode(120.0, 60.23, 60.23)], true);
        world.play(5);
        assert_eq!((world.plan.step, world.plan.presents), (LockStep::Rest, 0));
    }

    #[test]
    fn panels_far_from_the_console_are_never_locked() {
        for hz in [50.0, 90.0, 144.0] {
            let mut world = World::new(&[mode(hz, hz, hz)], true);
            world.play(30);
            assert_eq!(world.steps.iter().map(|&(_, step)| step).collect::<Vec<_>>(), [LockStep::Off], "{hz}");
            assert_eq!((world.plan.presents, world.plan.sound_pace), (0, 1.0));
            assert_eq!(presents_for(hz, CONSOLE_HZ), None);
        }
    }

    #[test]
    fn a_changed_panel_rate_gets_the_right_presents_within_two_seconds() {
        let mut world = World::new(&[mode(60.0, 60.23, 60.23), mode(120.0, 119.25, 120.0)], true);
        world.obeys = false;
        world.play(10);
        for (mode, presents) in [(0, 1), (1, 2), (0, 1)] {
            world.switch_mode(mode);
            world.play(2);
            assert_eq!(world.plan.presents, presents);
            world.repeats.clear();
            world.play(20);
            assert_eq!(world.repeats.len(), 0);
        }
    }

    #[test]
    fn a_restart_never_counts_a_pause_as_slowness() {
        let mut world = World::new(&both_modes(), true);
        world.play(20);
        for _ in 0..20 {
            world.play_slowly(1, 19.0);
            world.run_until(world.now + 3 * SECOND);
            let now = world.epoch + Duration::from_nanos(world.now);
            world.lock.restart(now, Duration::from_secs(5));
            world.play_slowly(4, 25.0);
            world.play(3);
        }
        assert_eq!(world.steps.iter().map(|&(_, step)| step).collect::<Vec<_>>(), [LockStep::Normal]);
        world.play_slowly(10, 25.0);
        assert_ne!(world.plan.step, LockStep::Normal);
    }

    #[test]
    fn leaving_and_returning_to_full_speed_locks_again_at_once() {
        let mut world = World::new(&[mode(60.0, 60.23, 60.23)], true);
        world.play(10);
        let measured = world.clock.hz();
        world.allowed = false;
        world.play(10);
        assert_eq!((world.plan.step, world.plan.presents, world.plan.ask_hz), (LockStep::Off, 0, None));
        assert_eq!(world.plan.sound_pace, 1.0);
        world.allowed = true;
        world.tick(5_000_000);
        assert_eq!((world.plan.step, world.plan.presents), (LockStep::Normal, 1));
        assert!((world.clock.hz().unwrap() - measured.unwrap()).abs() < 0.01);
    }

    fn input(now: Instant, panel_hz: f64) -> LockInput {
        LockInput {
            now,
            allowed: true,
            panel_hz: Some(panel_hz),
            console_hz: CONSOLE_HZ,
            engine_tick_hz: 60.0,
            emulated: Duration::from_secs_f64(1.0 / 60.0),
            skipped: false,
            can_deepen: false,
        }
    }

    #[test]
    fn the_lock_engages_and_releases_at_different_distances() {
        let start = Instant::now();
        let at = |ratio: f64| input(start, 2.0 * CONSOLE_HZ * ratio);
        let mut lock = DisplayLock::default();
        assert_eq!(lock.tick(&at(1.011)).presents, 0);
        assert_eq!(lock.tick(&at(1.0095)).presents, 2);
        assert_eq!(lock.tick(&at(1.012)).presents, 2);
        assert_eq!(lock.tick(&at(1.013)).presents, 0);
        assert_eq!(lock.tick(&at(1.012)).presents, 0);
    }

    #[test]
    fn a_rate_nobody_asked_for_settles_first() {
        let start = Instant::now();
        let mut lock = DisplayLock::default();
        for _ in 1..SETTLED_TICKS {
            assert_eq!(lock.tick(&input(start, 60.0)).presents, 0);
        }
        assert_eq!(lock.tick(&input(start, 60.0)).presents, 1);
    }

    #[test]
    fn many_skipped_frames_end_in_a_rest() {
        for (skip_every, step) in [(10, LockStep::Rest), (40, LockStep::Normal)] {
            let mut lock = DisplayLock::default();
            let start = Instant::now();
            let mut plan = None;
            for tick in 0..20 * 60 {
                let now = start + Duration::from_secs_f64(f64::from(tick) * 2.0 / 119.25);
                plan = Some(lock.tick(&LockInput { skipped: tick % skip_every == 0, ..input(now, 119.25) }));
            }
            assert_eq!(plan.unwrap().step, step, "{skip_every}");
        }
    }

    #[test]
    fn the_slowest_panel_in_the_band_is_not_a_slow_game() {
        let mut world = World::new(&[mode(120.0, 118.6, 118.6)], true);
        world.play(120);
        assert_eq!(world.steps.iter().map(|&(_, step)| step).collect::<Vec<_>>(), [LockStep::Normal]);
    }

    #[test]
    fn the_ceiling_is_a_little_above_the_locked_rate() {
        let plan = DisplayLock::default().tick(&input(Instant::now(), 119.25));
        assert!((plan.ceiling.as_secs_f64() * 59.625 * 1.015 - 1.0).abs() < 1e-6);
        assert!((plan.sound_pace - 0.9999).abs() < 1e-9);
    }

    #[test]
    fn the_highest_fitting_mode_up_to_120_is_wanted() {
        assert_eq!(wanted_refresh(&[60.000004, 120.00001], CONSOLE_HZ), Some(120.00001));
        assert_eq!(wanted_refresh(&[60.0, 90.0, 144.0], CONSOLE_HZ), Some(60.0));
        assert_eq!(wanted_refresh(&[50.0, 90.0, 144.0], CONSOLE_HZ), None);
        assert_eq!(wanted_refresh(&[60.0, 120.0, 240.0], CONSOLE_HZ * 2.0), Some(120.0));
        assert_eq!((presents_for(119.25, CONSOLE_HZ * 2.0), asked_refresh(CONSOLE_HZ * 2.0, false)), (Some(1), 120.0));
    }

    #[test]
    fn the_clock_starts_nominal_and_measures_through_gaps() {
        let mut clock = RefreshClock::default();
        clock.shown(1);
        assert_eq!(clock.hz(), None);
        clock.nominal(120.0);
        let mut at = 0.0;
        for present in 0..=CLEAN_INTERVALS {
            assert_eq!(clock.hz(), Some(120.0));
            clock.shown(ns(at));
            at += match present % 40 {
                20 => 2.0,
                _ => 1.0,
            } / 119.25;
        }
        assert!((clock.hz().unwrap() - 119.25).abs() < 0.001);
        clock.shown(ns(at + 3.0));
        clock.shown(ns(at + 1.0));
        assert!((clock.hz().unwrap() - 119.25).abs() < 0.001);
        clock.nominal(119.9);
        assert!((clock.hz().unwrap() - 119.25).abs() < 0.001);
        clock.nominal(60.0);
        assert_eq!(clock.hz(), Some(60.0));
    }

    fn held(presents: &[(u32, u64)], wanted: u32) -> Held {
        let mut pictures = HeldPictures::default();
        for &(id, refresh) in presents {
            pictures.shown(id, SECOND + ns(refresh as f64 / 119.25), 119.25, wanted);
        }
        pictures.take()
    }

    #[test]
    fn held_pictures_count_repeats_and_drops() {
        let counts = |shown, repeated, dropped| Held { shown, repeated, dropped };
        assert_eq!(held(&[(0, 0), (1, 1), (2, 2), (3, 3)], 1), counts(4, 0, 0));
        assert_eq!(held(&[(0, 0), (1, 3), (2, 4)], 1), counts(3, 2, 0));
        assert_eq!(held(&[(0, 0), (1, 2), (2, 4)], 2), counts(3, 0, 0));
        assert_eq!(held(&[(0, 0), (1, 2), (2, 5)], 2), counts(3, 1, 0));
        assert_eq!(held(&[(0, 0), (4, 4), (5, 5)], 1), counts(6, 0, 0), "times that were never reported");
        assert_eq!(held(&[(0, 0), (2, 1), (3, 2)], 1), counts(3, 0, 1), "a present the display passed over");
        assert_eq!(held(&[(u32::MAX, 0), (0, 1), (1, 2)], 1), counts(3, 0, 0));
        assert_eq!(held(&[(7, 0), (7, 1), (8, 1)], 1), counts(2, 0, 0));
        assert_eq!(held(&[(0, 0), (1, 119), (2, 120)], 1), counts(3, 0, 0), "a pause");
        assert_eq!(held(&[(900, 0), (0, 1), (1, 2)], 1), counts(3, 0, 0), "ids that start again");
    }

    #[test]
    fn taking_the_counts_keeps_the_chain() {
        let mut pictures = HeldPictures::default();
        pictures.shown(1, SECOND, 60.0, 1);
        assert_eq!(pictures.take().shown, 1);
        pictures.shown(2, SECOND + ns(2.0 / 60.0), 60.0, 1);
        assert_eq!(pictures.take(), Held { shown: 1, repeated: 1, dropped: 0 });
        assert_eq!(pictures.take(), Held::default());
    }
}
