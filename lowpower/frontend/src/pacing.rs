use std::time::{Duration, Instant};

use zakuro_common::display_lock::wanted_refresh;

use crate::settings::UNLIMITED;

pub fn caps(refresh: Option<f64>) -> Vec<u32> {
    let most = most(refresh);
    [20, 30, 60, 90, 120, UNLIMITED].into_iter().filter(|&cap| cap <= 60 || if cap == UNLIMITED { most > 60.0 } else { cap as f64 <= most }).collect()
}

fn most(refresh: Option<f64>) -> f64 {
    refresh.map(f64::round).filter(|&rate| rate > 0.0).unwrap_or(60.0)
}

pub fn shown(cap: u32, refresh: Option<f64>) -> f64 {
    match cap {
        0..=60 => cap.max(1) as f64,
        _ => (cap as f64).min(most(refresh)).max(60.0),
    }
}

pub fn every(shown: f64) -> u64 {
    (60.0 / shown).ceil().max(1.0) as u64
}

pub fn presents(frame: u64, per_frame: f64) -> Vec<f64> {
    let first = (frame as f64 * per_frame - 1e-9).ceil() as u64;
    let last = ((frame + 1) as f64 * per_frame - 1e-9).ceil() as u64;
    (first..last).map(|present| (present as f64 / per_frame - frame as f64).max(0.0)).collect()
}

pub fn fast_speed(setting: u32) -> Option<f64> {
    (setting != UNLIMITED).then_some(setting.clamp(2, 4) as f64)
}

pub fn to_cap(cap: u32, interpolation: bool) -> bool {
    !interpolation && (60..=120).contains(&cap)
}

pub fn rate(cap: u32, interpolation: bool) -> u32 {
    if to_cap(cap, interpolation) { cap } else { cap.clamp(20, 60) }
}

pub struct ToCap {
    pub speed: f64,
    from: (u64, u64),
    own: u32,
    seen: u32,
    since: u32,
    hold: u32,
    backoff: u32,
}

impl Default for ToCap {
    fn default() -> Self {
        ToCap { speed: 1.0, from: (0, 0), own: 0, seen: 0, since: 0, hold: 0, backoff: 2 }
    }
}

impl ToCap {
    pub fn window(&mut self, frame: u64, pictures: u64, cap: u32) {
        let (frames, made) = (frame.saturating_sub(self.from.0), pictures.saturating_sub(self.from.1));
        self.from = (frame, pictures);
        if made == 0 || frames == 0 {
            return;
        }
        let per = frames as f64 / made as f64;
        let whole = (per.round() as u32).max(1);
        let even = (per - whole as f64).abs() < 0.15;
        self.since += 1;
        if self.speed > 1.0 {
            if !even || whole != self.own {
                if self.since <= 1 {
                    self.backoff = (self.backoff * 2).min(64);
                    self.hold = self.backoff;
                } else if self.since > 10 {
                    self.backoff = 2;
                }
                (self.speed, self.seen) = (1.0, 0);
            }
            return;
        }
        if self.hold > 0 {
            self.hold -= 1;
            return;
        }
        self.seen = if even && whole == self.own { self.seen + 1 } else { 1 };
        self.own = whole;
        if even && (2..=4).contains(&whole) && self.seen >= 2 {
            (self.speed, self.since) = ((cap as f64 * whole as f64 / 60.0).clamp(1.0, 4.0), 0);
        }
    }
}

pub const MOST_BEHIND: u32 = 4;

pub fn still_behind(late: Duration, pace: Duration, one_frame_after_a_stall: bool) -> Duration {
    if late <= pace * MOST_BEHIND {
        late
    } else if one_frame_after_a_stall && !pace.is_zero() {
        Duration::from_nanos((late.as_nanos() % pace.as_nanos()) as u64)
    } else {
        pace * MOST_BEHIND
    }
}

pub const CONSOLE_HZ: f64 = 268_111_856.0 / 4_481_136.0;
pub const ENGINE_HZ: f64 = 60.0;
pub const LOCK_GRACE: Duration = Duration::from_secs(5);
const LOCKED_CATCH_UP: u32 = 3;

pub fn furthest_behind_the_screen(now: Instant, ceiling: Duration) -> Instant {
    now - ceiling * LOCKED_CATCH_UP
}

pub fn nudged_to_mid_refresh(next: Instant, slack: Duration, period: Duration) -> Instant {
    let error = slack.as_secs_f64() - period.as_secs_f64() / 2.0;
    let nudge = Duration::from_secs_f64((error.abs() / 4.0).min(0.001));
    if error > 0.0 { next + nudge } else { next - nudge }
}

pub struct LockConditions {
    pub follows_screen: bool,
    pub plain_speed: bool,
    pub in_room: bool,
    pub probing: bool,
    pub shown: f64,
}

impl LockConditions {
    pub fn allow_lock(&self) -> bool {
        self.follows_screen && self.plain_speed && !self.in_room && !self.probing && (self.shown <= 60.0 || self.shown.round() == 120.0)
    }
}

pub fn refresh_to_ask(wanted_hz: f32, offered: &[f32], strong: bool) -> f64 {
    if !strong || !offered.iter().any(|&hz| hz > 61.0) {
        return 0.0;
    }
    wanted_refresh(offered, CONSOLE_HZ).map_or(60.0, |offered| offered.min(wanted_hz) as f64)
}

#[derive(Debug, PartialEq)]
pub enum Showing {
    Nothing,
    SameAgain,
    Pictures(Vec<f64>),
}

pub struct TickPictures {
    pub frame: u64,
    pub presented: u64,
    pub every: u64,
    pub per_frame: f64,
    pub filling: bool,
    pub skip: bool,
    pub waiting: bool,
    pub screen_holds: bool,
}

impl TickPictures {
    pub fn due(&self) -> bool {
        self.frame >= self.presented + self.every && (!self.skip || self.waiting && !self.screen_holds)
    }

    pub fn showing(&self) -> Showing {
        if self.due() || (self.filling && !self.skip) {
            Showing::Pictures(if self.per_frame > 1.0 { presents(self.frame, self.per_frame) } else { vec![0.0] })
        } else if self.screen_holds && !self.skip {
            Showing::SameAgain
        } else {
            Showing::Nothing
        }
    }
}

#[derive(Default)]
pub struct ScreenClock {
    due: Option<Instant>,
}

impl ScreenClock {
    const FORGIVEN_A_TICK: f64 = 0.1;

    pub fn is_behind(&mut self, now: Instant, period: Duration) -> bool {
        let due = self.due.map_or(now, |due| due + period);
        let late = now.saturating_duration_since(due).min(period * MOST_BEHIND);
        self.due = Some(now - late.mul_f64(1.0 - Self::FORGIVEN_A_TICK));
        late > period / 2
    }
}

pub struct GpuLoad {
    waited_for_gpu: f64,
    held_by_screen: f64,
    tick_in_periods: f64,
}

impl Default for GpuLoad {
    fn default() -> Self {
        GpuLoad { waited_for_gpu: 1.0, held_by_screen: 0.0, tick_in_periods: 1.0 }
    }
}

impl GpuLoad {
    const TICKS: f64 = 30.0;
    const LONGEST_TICK: f64 = 1.5;
    const SLOWER_THAN_THE_SCREEN: f64 = 1.05;

    pub fn tick(&mut self, took: Duration, waited_for_gpu: Duration, held_by_screen: Duration, screen_period: Option<Duration>) {
        let took = took.as_secs_f64().max(1e-6);
        let tick_in_periods = screen_period.map_or(1.0, |period| (took / period.as_secs_f64()).min(Self::LONGEST_TICK));
        for (average, latest) in [
            (&mut self.waited_for_gpu, waited_for_gpu.as_secs_f64() / took),
            (&mut self.held_by_screen, held_by_screen.as_secs_f64() / took),
            (&mut self.tick_in_periods, tick_in_periods),
        ] {
            *average += (latest - *average) / Self::TICKS;
        }
    }

    pub fn share(&self) -> f64 {
        let screen_waits_for_the_gpu = self.tick_in_periods > Self::SLOWER_THAN_THE_SCREEN;
        self.waited_for_gpu + if screen_waits_for_the_gpu { self.held_by_screen } else { 0.0 }
    }
}

pub const FAST_SPEEDS: [u32; 4] = [2, 3, 4, UNLIMITED];

pub fn fast_every(frames: f64, shown: f64) -> u64 {
    (frames / shown - 1e-9).ceil().max(1.0) as u64
}

#[derive(Default)]
pub struct Skipping {
    kept: f64,
    keeping: bool,
}

impl Skipping {
    const AHEAD: f64 = 0.05;

    pub fn keep(&mut self, since: f64) -> bool {
        if self.keeping && self.kept > since + Self::AHEAD {
            self.keeping = false;
        } else if !self.keeping && self.kept <= since {
            self.keeping = true;
        }
        if self.keeping {
            self.kept += 1.0 / 60.0;
        }
        self.keeping
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use zakuro_common::display_lock::{DisplayLock, LockInput, LockPlan, LockStep, RefreshClock};

    const SECOND: f64 = 1e9;
    const WAITING_BUFFERS: usize = 2;
    const DRIFTS_AFTER: f64 = 6.0 * SECOND;

    #[derive(Clone, Copy, PartialEq)]
    enum Pacing {
        Shipped,
        EverySwapHeld,
        Timer,
    }

    struct Screen {
        now: f64,
        panel_period: f64,
        compositor_period: f64,
        composes_at: f64,
        refreshes_at: f64,
        loses_the_panel: bool,
        idle_at: f64,
        unswapped: VecDeque<u64>,
        waiting: VecDeque<u64>,
        latched: Option<u64>,
        shown: Vec<(f64, u64)>,
        clock: RefreshClock,
    }

    impl Screen {
        fn new(nominal: f64, panel_hz: f64, compositor_hz: f64, loses_the_panel: bool) -> Self {
            let mut clock = RefreshClock::default();
            clock.nominal(nominal);
            let period = SECOND / panel_hz;
            Screen {
                now: 0.0,
                panel_period: period,
                compositor_period: SECOND / compositor_hz,
                composes_at: period / 2.0,
                refreshes_at: period,
                loses_the_panel,
                idle_at: 0.0,
                unswapped: VecDeque::new(),
                waiting: VecDeque::new(),
                latched: None,
                shown: Vec::new(),
                clock,
            }
        }

        fn drifts(&self) -> bool {
            self.loses_the_panel && self.composes_at - self.idle_at > DRIFTS_AFTER
        }

        fn interval(&self) -> f64 {
            if self.drifts() { SECOND / 60.0 } else { self.compositor_period }
        }

        fn fill(&mut self) {
            while self.waiting.len() < WAITING_BUFFERS && !self.unswapped.is_empty() {
                self.waiting.extend(self.unswapped.pop_front());
            }
        }

        fn step(&mut self) {
            if self.composes_at <= self.refreshes_at {
                self.now = self.composes_at;
                if self.latched.is_none() {
                    self.latched = self.waiting.pop_front();
                }
                if self.latched.is_none() {
                    if self.drifts() {
                        self.composes_at = self.refreshes_at - self.panel_period / 2.0;
                    }
                    self.idle_at = self.composes_at;
                }
                self.composes_at += self.interval();
            } else {
                self.now = self.refreshes_at;
                self.refreshes_at += self.panel_period;
                if let Some(picture) = self.latched.take() {
                    self.clock.shown(self.now as u64);
                    self.shown.push((self.now, picture));
                }
            }
            self.fill();
        }

        fn run_until(&mut self, at: f64) {
            while self.composes_at.min(self.refreshes_at) <= at {
                self.step();
            }
            self.now = self.now.max(at);
        }

        fn wait_until_shown(&mut self) {
            while !self.unswapped.is_empty() {
                self.step();
            }
        }

        fn swap(&mut self, picture: u64, swaps: u32) {
            self.unswapped.extend((0..swaps).map(|_| picture));
            self.fill();
        }
    }

    struct Play {
        screen: Screen,
        pacing: Pacing,
        cap: f64,
        epoch: Instant,
        next: Instant,
        lock: DisplayLock,
        plan: Option<LockPlan>,
        holds: bool,
        frame: u64,
        presented: u64,
        picture: u64,
        random: u32,
        steps: Vec<LockStep>,
    }

    impl Play {
        fn new(pacing: Pacing, cap: f64, screen: Screen) -> Self {
            let epoch = Instant::now();
            Play { screen, pacing, cap, epoch, next: epoch, lock: DisplayLock::default(), plan: None, holds: false, frame: 0, presented: 0, picture: 0, random: 1, steps: Vec::new() }
        }

        fn now(&self) -> Instant {
            self.epoch + Duration::from_nanos(self.screen.now as u64)
        }

        fn work(&mut self) -> f64 {
            self.random = self.random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            5e6 + f64::from(self.random >> 12) * 4e6 / f64::from(1u32 << 20)
        }

        fn tick(&mut self) {
            let now = self.now();
            let plan = self.lock.tick(&LockInput {
                now,
                allowed: self.pacing != Pacing::Timer,
                panel_hz: self.screen.clock.hz(),
                console_hz: CONSOLE_HZ,
                engine_tick_hz: ENGINE_HZ,
                emulated: Duration::from_secs_f64(1.0 / ENGINE_HZ),
                skipped: false,
                can_deepen: false,
            });
            self.steps.push(plan.step);
            let near_60 = self.screen.interval() > SECOND / 62.0;
            let holds = plan.presents == 2 || plan.presents == 1 && (self.pacing == Pacing::EverySwapHeld || !near_60);
            if std::mem::replace(&mut self.holds, holds) != holds {
                self.next = if holds { furthest_behind_the_screen(now, plan.ceiling) } else { now };
            }
            self.plan = Some(plan);
            let work = self.work();
            self.screen.run_until(self.screen.now + work);
            self.frame += 1;
            let per_frame = if plan.presents > 0 { (self.cap / 60.0).min(f64::from(plan.presents)) } else { self.cap / 60.0 };
            let tick = TickPictures {
                frame: self.frame,
                presented: self.presented,
                every: every(self.cap),
                per_frame,
                filling: false,
                skip: false,
                waiting: false,
                screen_holds: holds,
            };
            if holds {
                self.screen.wait_until_shown();
            }
            match tick.showing() {
                Showing::Pictures(pictures) => {
                    self.presented = self.frame;
                    let swaps = if holds { zakuro_gpu::swaps_for(plan.presents, Some(zakuro_gpu::Timing { at: 0.0, step: 1.0 / per_frame })) } else { 1 };
                    for _ in pictures {
                        self.picture += 1;
                        self.screen.swap(self.picture, swaps);
                    }
                }
                Showing::SameAgain => self.screen.swap(self.picture, plan.presents),
                Showing::Nothing => {}
            }
            self.wait_for_the_next(plan);
        }

        fn wait_for_the_next(&mut self, plan: LockPlan) {
            let follows = plan.presents == 1 && !self.holds;
            let pace = if self.holds { plan.ceiling } else { Duration::from_secs_f64(self.screen.clock.hz().filter(|_| follows).map_or(1.0 / 60.0, |hz| 1.0 / hz)) };
            self.next += pace;
            if follows {
                let slack = (self.screen.composes_at - self.screen.now).rem_euclid(self.screen.interval());
                self.next = nudged_to_mid_refresh(self.next, Duration::from_nanos(slack as u64), pace);
            }
            let now = self.now();
            if self.next > now {
                self.screen.run_until((self.next - self.epoch).as_nanos() as f64);
            } else if self.holds {
                self.next = self.next.max(furthest_behind_the_screen(now, pace));
            } else {
                self.next = now - still_behind(now - self.next, pace, true);
            }
        }

        fn run(&mut self, seconds: f64) {
            let until = self.screen.now + seconds * SECOND;
            while self.screen.now < until {
                self.tick();
            }
        }

        fn uneven_a_minute(&self, from: f64, refreshes_wanted: u64) -> f64 {
            let mut pictures: Vec<(f64, u64)> = self.screen.shown.iter().copied().filter(|&(at, _)| at >= from * SECOND).collect();
            pictures.dedup_by_key(|&mut (_, picture)| picture);
            let uneven = pictures.windows(2).skip(1).filter(|pair| ((pair[1].0 - pair[0].0) / self.screen.panel_period).round() as u64 != refreshes_wanted).count();
            uneven as f64 * 60.0 / (self.screen.now / SECOND - from)
        }
    }

    fn uneven(pacing: Pacing, cap: f64, screen: Screen, refreshes_wanted: u64) -> f64 {
        let mut play = Play::new(pacing, cap, screen);
        play.run(300.0);
        play.uneven_a_minute(20.0, refreshes_wanted)
    }

    fn screen_120() -> Screen {
        Screen::new(120.0, 119.25, 120.0, false)
    }

    fn screen_60(loses_the_panel: bool) -> Screen {
        Screen::new(60.0, 60.23, 60.23, loses_the_panel)
    }

    #[test]
    fn at_120_hz_every_cap_is_even() {
        for (cap, refreshes) in [(20.0, 6), (30.0, 4), (60.0, 2), (120.0, 1)] {
            assert_eq!(uneven(Pacing::Shipped, cap, screen_120(), refreshes), 0.0, "{cap}");
        }
    }

    #[test]
    fn at_60_hz_a_30_cap_needs_its_idle_refreshes() {
        let timer = uneven(Pacing::Timer, 30.0, screen_60(true), 2);
        let every_swap = uneven(Pacing::EverySwapHeld, 30.0, screen_60(true), 2);
        println!("30 cap, uneven a minute: timer {timer:.1}, every refresh swapped {every_swap:.1}");
        assert!(timer > 5.0 && every_swap > 5.0, "{timer} {every_swap}");
        for loses_the_panel in [false, true] {
            assert_eq!(uneven(Pacing::Shipped, 30.0, screen_60(loses_the_panel), 2), 0.0);
            assert_eq!(uneven(Pacing::Shipped, 20.0, screen_60(loses_the_panel), 3), 0.0);
        }
    }

    #[test]
    fn at_60_hz_a_full_rate_game_is_as_even_as_its_compositor_allows() {
        let timer = uneven(Pacing::Timer, 60.0, screen_60(true), 1);
        let shipped = uneven(Pacing::Shipped, 60.0, screen_60(true), 1);
        println!("60 fps, compositor loses the panel, uneven a minute: timer {timer:.1}, locked {shipped:.1}");
        assert!([timer, shipped].iter().all(|uneven| (13.0..=15.0).contains(uneven)) && (shipped - timer).abs() < 0.5, "{timer} {shipped}");
        assert_eq!(uneven(Pacing::Shipped, 60.0, screen_60(false), 1), 0.0);
    }

    #[test]
    fn a_menu_pause_does_not_let_go_of_the_lock() {
        let mut play = Play::new(Pacing::Shipped, 60.0, screen_120());
        play.run(30.0);
        for _ in 0..40 {
            play.screen.swap(play.picture, 1);
            play.screen.run_until(play.screen.now + 0.25 * SECOND);
        }
        play.next = play.now();
        let resumed_at = play.screen.now / SECOND;
        play.lock.restart(play.now(), LOCK_GRACE);
        play.run(60.0);
        assert!(play.steps.iter().skip(1).all(|&step| step == LockStep::Normal));
        assert_eq!(play.uneven_a_minute(resumed_at + 1.0, 2), 0.0);
    }

    #[test]
    fn each_tick_fills_its_refreshes_at_every_cap() {
        let tick = |cap: f64, presents: u32, frame: u64, presented: u64, skip: bool| {
            let per_frame = (cap / 60.0).min(f64::from(presents));
            let pictures = TickPictures { frame, presented, every: every(cap), per_frame, filling: false, skip, waiting: true, screen_holds: true };
            match pictures.showing() {
                Showing::Pictures(shown) => shown.len() as u32 * zakuro_gpu::swaps_for(presents, Some(zakuro_gpu::Timing { at: 0.0, step: 1.0 / per_frame })),
                Showing::SameAgain => presents,
                Showing::Nothing => 0,
            }
        };
        for cap in [20.0, 30.0, 60.0, 120.0] {
            for presents in [1, 2] {
                for since in 0..3 {
                    assert_eq!(tick(cap, presents, 6 + since, 6, false), presents, "{cap} {presents} {since}");
                    assert_eq!(tick(cap, presents, 6 + since, 6, true), 0, "a skipped frame swaps nothing");
                }
            }
        }
    }

    #[test]
    fn without_the_lock_only_a_due_picture_is_shown() {
        let tick = |frame, skip, waiting, per_frame| TickPictures { frame, presented: 6, every: 2, per_frame, filling: false, skip, waiting, screen_holds: false }.showing();
        assert_eq!(tick(7, false, false, 0.5), Showing::Nothing);
        assert_eq!(tick(8, false, false, 0.5), Showing::Pictures(vec![0.0]));
        assert_eq!(tick(8, true, false, 0.5), Showing::Nothing);
        assert_eq!(tick(8, true, true, 0.5), Showing::Pictures(vec![0.0]));
        assert_eq!(tick(8, false, false, 2.0), Showing::Pictures(vec![0.0, 0.5]));
    }

    #[test]
    fn the_lock_is_allowed_only_in_plain_play_at_full_speed() {
        let play = |shown| LockConditions { follows_screen: true, plain_speed: true, in_room: false, probing: false, shown };
        assert_eq!([20.0, 30.0, 60.0, 90.0, 120.0, 144.0].map(|shown| play(shown).allow_lock()), [true, true, true, false, true, false]);
        assert!(!LockConditions { follows_screen: false, ..play(60.0) }.allow_lock());
        assert!(!LockConditions { plain_speed: false, ..play(60.0) }.allow_lock());
        assert!(!LockConditions { in_room: true, ..play(60.0) }.allow_lock());
        assert!(!LockConditions { probing: true, ..play(60.0) }.allow_lock());
    }

    #[test]
    fn a_faster_mode_is_asked_for_only_where_it_is_offered() {
        assert_eq!(refresh_to_ask(120.0, &[60.0, 120.0], true), 120.0);
        assert_eq!(refresh_to_ask(60.0, &[60.0, 120.0], true), 60.0);
        assert_eq!(refresh_to_ask(120.0, &[144.0, 60.0, 120.0], true), 120.0);
        assert_eq!(refresh_to_ask(120.0, &[60.0, 144.0], true), 60.0);
        assert_eq!(refresh_to_ask(120.0, &[60.0, 90.0], true), 60.0);
        assert_eq!([&[60.0][..], &[]].map(|offered| refresh_to_ask(120.0, offered, true)), [0.0; 2]);
        assert_eq!(refresh_to_ask(120.0, &[60.0, 120.0], false), 0.0, "small devices keep their mode");
    }

    #[test]
    fn a_stall_is_forgiven_but_slowness_is_not() {
        let ms = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
        let period = ms(16.77);
        let mut now = Instant::now();
        let mut clock = ScreenClock::default();
        let mut tick = |took: f64| {
            now += ms(took);
            clock.is_behind(now, period)
        };
        assert!((0..100).all(|_| !tick(16.77)));
        assert!(tick(50.0));
        let after: Vec<bool> = (0..60).map(|_| tick(16.77)).collect();
        assert!(!after[20]);
        let slow: Vec<bool> = (0..60).map(|_| tick(20.0)).collect();
        assert!(slow[10..].iter().all(|&behind| behind));
    }

    const SKIPPING_HELPS: f64 = 0.15;

    fn load_after(ticks: impl IntoIterator<Item = f64>, gpu: f64, screen: f64) -> f64 {
        let ms = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
        let mut load = GpuLoad::default();
        for _ in 0..300 {
            load.tick(ms(16.6), Duration::ZERO, Duration::ZERO, Some(ms(16.6)));
        }
        ticks.into_iter().map(|took| {
            load.tick(ms(took), ms(took * gpu), ms(took * screen), Some(ms(16.6)));
            load.share()
        }).fold(0.0, f64::max)
    }

    #[test]
    fn waiting_for_the_screen_is_not_load() {
        for held in [0.21, 0.32, 0.9] {
            assert!(load_after([16.6; 600], 0.0, held) < 1e-3, "{held}");
            assert!(load_after([15.4, 17.8].repeat(300), 0.0, held) < 1e-3, "uneven ticks at {held}");
            let one_stall_a_second = (0..600).map(|tick| if tick % 60 == 30 { 50.0 } else { 16.6 });
            assert!(load_after(one_stall_a_second, 0.0, held) < 1e-3, "stalls at {held}");
        }
        assert!((load_after([16.6; 600], 0.1, 0.32) - 0.1).abs() < 1e-3);
    }

    #[test]
    fn a_gpu_too_slow_for_the_screen_is_load() {
        assert!(load_after([16.6; 600], 0.4, 0.0) > SKIPPING_HELPS);
        assert!(load_after([20.0; 60], 0.0, 0.4) > SKIPPING_HELPS);
    }

    #[test]
    fn a_30_cap_stays_even_for_ten_minutes_whatever_rate_is_named_at_the_start() {
        for nominal in [59.94, 60.0, 60.24, 60.26] {
            for loses_the_panel in [false, true] {
                let mut play = Play::new(Pacing::Shipped, 30.0, Screen::new(nominal, 60.25, 60.25, loses_the_panel));
                play.run(620.0);
                let uneven = play.uneven_a_minute(20.0, 2);
                assert!(uneven <= 0.6 && !play.holds, "{nominal} {loses_the_panel} {uneven}");
                assert!((play.screen.clock.hz().unwrap() - 60.25).abs() < 0.01, "{nominal}");
            }
        }
    }

    #[test]
    fn a_stall_is_caught_up_by_one_frame_only_when_asked() {
        let ms = Duration::from_millis;
        for late in [0, 9, 16, 40, 64] {
            assert_eq!([false, true].map(|one| still_behind(ms(late), ms(16), one)), [ms(late); 2]);
        }
        assert_eq!(still_behind(ms(300), ms(16), false), ms(64));
        assert_eq!(still_behind(ms(300), ms(16), true), ms(12));
        assert_eq!([false, true].map(|one| still_behind(ms(300), Duration::ZERO, one)), [Duration::ZERO; 2]);
    }

    #[test]
    fn a_game_goes_as_fast_as_the_cap_shows_its_pictures() {
        let mut to_cap = ToCap::default();
        to_cap.window(60, 30, 60);
        assert_eq!(to_cap.speed, 1.0);
        to_cap.window(120, 60, 60);
        assert_eq!(to_cap.speed, 2.0);
        to_cap.window(180, 90, 60);
        assert_eq!(to_cap.speed, 2.0);
        to_cap.window(240, 95, 60);
        assert_eq!(to_cap.speed, 1.0);
        to_cap.window(300, 155, 60);
        to_cap.window(360, 215, 60);
        assert_eq!(to_cap.speed, 1.0);
        let mut clock = ToCap::default();
        clock.window(60, 30, 60);
        clock.window(120, 60, 60);
        assert_eq!(clock.speed, 2.0);
        clock.window(180, 75, 60);
        assert_eq!(clock.speed, 1.0);
        clock.window(240, 105, 60);
        clock.window(300, 135, 60);
        clock.window(360, 165, 60);
        assert_eq!(clock.speed, 1.0);
        let mut fast = ToCap::default();
        fast.window(60, 30, 120);
        fast.window(120, 60, 120);
        assert_eq!(fast.speed, 4.0);
    }


    #[test]
    fn caps_above_60_need_the_display() {
        assert_eq!(caps(None), [20, 30, 60]);
        assert_eq!(caps(Some(60.02)), [20, 30, 60]);
        assert_eq!(caps(Some(59.94)), [20, 30, 60]);
        assert_eq!(caps(Some(90.0)), [20, 30, 60, 90, UNLIMITED]);
        assert_eq!(caps(Some(119.88)), [20, 30, 60, 90, 120, UNLIMITED]);
        assert_eq!(caps(Some(144.0)), [20, 30, 60, 90, 120, UNLIMITED]);
        assert_eq!(caps(Some(75.0)), [20, 30, 60, UNLIMITED]);
    }

    #[test]
    fn caps_show_no_faster_than_the_display() {
        assert_eq!([20, 30, 60].map(|cap| shown(cap, Some(120.0))), [20.0, 30.0, 60.0]);
        assert_eq!([90, 120, UNLIMITED].map(|cap| shown(cap, Some(120.0))), [90.0, 120.0, 120.0]);
        assert_eq!([90, 120, UNLIMITED].map(|cap| shown(cap, Some(59.94))), [60.0, 60.0, 60.0]);
        assert_eq!([90, 120, UNLIMITED].map(|cap| shown(cap, None)), [60.0, 60.0, 60.0]);
        assert_eq!(shown(UNLIMITED, Some(143.86)), 144.0);
        assert_eq!(shown(120, Some(90.0)), 90.0);
        assert_eq!((shown(0, None), shown(45, None)), (1.0, 45.0));
    }

    #[test]
    fn presents_a_second_at_each_cap() {
        assert_eq!([60.0, 30.0, 20.0].map(every), [1, 2, 3]);
        for (rate, counts) in [(120.0, vec![2, 2, 2]), (90.0, vec![2, 1, 2, 1]), (144.0, vec![3, 2, 3, 2, 2])] {
            let per_frame = rate / 60.0;
            assert_eq!((0..counts.len() as u64).map(|frame| presents(frame, per_frame).len()).collect::<Vec<_>>(), counts, "{rate}");
            assert_eq!((0..60).map(|frame| presents(frame, per_frame).len()).sum::<usize>(), rate as usize);
            let gaps: Vec<f64> = (6000..6060).flat_map(|frame| presents(frame, per_frame).into_iter().map(move |at| frame as f64 + at)).collect::<Vec<_>>().windows(2).map(|pair| pair[1] - pair[0]).collect();
            assert!(gaps.iter().all(|gap| (gap - 1.0 / per_frame).abs() < 1e-6), "{rate} {gaps:?}");
        }
        assert_eq!(presents(0, 2.0), [0.0, 0.5]);
        assert!(matches!(presents(1, 1.5)[..], [at] if (at - 1.0 / 3.0).abs() < 1e-9));
    }

    #[test]
    fn fast_forward_goes_that_many_times_as_fast() {
        assert_eq!(FAST_SPEEDS.map(fast_speed), [Some(2.0), Some(3.0), Some(4.0), None]);
        assert_eq!(fast_every(120.0, 60.0), 2);
        assert_eq!(fast_every(180.0, 60.0), 3);
        assert_eq!(fast_every(240.0, 120.0), 2);
        assert_eq!(fast_every(120.0, 30.0), 4);
        assert_eq!(fast_every(60.0, 120.0), 1);
        assert_eq!(fast_every(500.0, 60.0), 9);
    }

    #[test]
    fn fast_forward_keeps_sound_as_long_as_the_time() {
        for speed in [2.0, 3.0, 4.0, 10.0] {
            let mut skipping = Skipping::default();
            let frames = (60.0 * speed * 10.0) as usize;
            let kept = (0..frames).filter(|&frame| skipping.keep(frame as f64 / 60.0 / speed)).count();
            assert!((kept as f64 / 60.0 - 10.0).abs() < 0.1, "{speed} {kept}");
        }
        let mut skipping = Skipping::default();
        let pattern: Vec<bool> = (0..48).map(|frame| skipping.keep(frame as f64 / 120.0)).collect();
        assert!(pattern.windows(2).filter(|pair| pair[0] != pair[1]).count() <= 8, "{pattern:?}");
    }
}
