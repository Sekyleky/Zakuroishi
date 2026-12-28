use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use zakuro_common::display_lock::{Held, HeldPictures, RefreshClock};

pub static PACED_SHOWN: AtomicU64 = AtomicU64::new(0);
pub static PACED_LATE: AtomicU64 = AtomicU64::new(0);
pub static PACED_WORST_NS: AtomicU64 = AtomicU64::new(0);

const PAUSE_NS: u64 = 500_000_000;

#[derive(Default)]
pub(crate) struct Lateness {
    period: Option<Duration>,
    period_before: Option<Duration>,
    from: u32,
    last: Option<(u32, u64)>,
}

impl Lateness {
    pub fn set_period(&mut self, period: Option<Duration>, presented: u32) {
        if self.period != period {
            *self = Self { period, period_before: self.period, from: presented, last: None };
        }
    }

    pub fn shown(&mut self, id: u32, at: u64, refresh: u64) -> Option<(u64, bool)> {
        let period = self.period?;
        if refresh == 0 || at == 0 || !self.in_this_period(id) {
            return None;
        }
        let hold = u64::from(refreshes_in(period, refresh)) * refresh;
        self.last.replace((id, at))
            .filter(|&(before, _)| id.wrapping_sub(before) == 1)
            .map(|(_, before)| at.saturating_sub(before))
            .filter(|&gap| gap < PAUSE_NS)
            .map(|gap| (gap, gap > hold + refresh / 2))
    }

    pub fn wanted_refreshes(&self, id: u32, refresh: u64) -> u32 {
        let period = if self.in_this_period(id) { self.period } else { self.period_before };
        period.filter(|_| refresh > 0).map_or(1, |period| refreshes_in(period, refresh))
    }

    fn in_this_period(&self, id: u32) -> bool {
        id.wrapping_sub(self.from) as i32 > 0
    }
}

fn refreshes_in(period: Duration, refresh: u64) -> u32 {
    ((period.as_nanos() as u64 + refresh / 2) / refresh).max(1) as u32
}

#[derive(Default)]
pub(crate) struct ScreenTimes {
    clock: RefreshClock,
    held: HeldPictures,
}

impl ScreenTimes {
    pub fn refresh_reported(&mut self, refresh_ns: u64) {
        if refresh_ns > 0 {
            self.clock.nominal(1e9 / refresh_ns as f64);
        }
    }

    pub fn shown(&mut self, id: u32, at_ns: u64, wanted: u32) {
        let known = at_ns > 0 && i64::try_from(at_ns).is_ok();
        let Some(panel_hz) = self.clock.hz().filter(|_| known) else { return };
        self.clock.shown(at_ns);
        self.held.shown(id, at_ns, panel_hz, wanted);
    }

    pub fn panel_hz(&self) -> Option<f64> {
        self.clock.hz()
    }

    pub fn take_held(&mut self) -> Held {
        self.held.take()
    }
}

pub(crate) fn count(gap: u64, late: bool) {
    PACED_SHOWN.fetch_add(1, Relaxed);
    PACED_LATE.fetch_add(u64::from(late), Relaxed);
    PACED_WORST_NS.fetch_max(gap, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: u64 = 8_000_000;
    const START: u64 = 1_000_000_000;

    fn started(refreshes: u64, id: u32) -> Lateness {
        let mut lateness = Lateness::default();
        lateness.set_period(Some(Duration::from_nanos(REFRESH * refreshes)), id.wrapping_sub(1));
        assert_eq!(lateness.shown(id, START, REFRESH), None);
        lateness
    }

    #[test]
    fn a_picture_is_late_past_half_a_refresh_over_its_time() {
        let mut lateness = started(2, 11);
        assert_eq!(lateness.shown(12, START + REFRESH * 2, REFRESH), Some((REFRESH * 2, false)));
        assert_eq!(lateness.shown(13, START + REFRESH * 5, REFRESH), Some((REFRESH * 3, true)));
        assert_eq!(lateness.shown(14, START + REFRESH * 7, REFRESH + 40_000), Some((REFRESH * 2, false)));
        let mut lateness = started(1, u32::MAX);
        assert_eq!(lateness.shown(0, START + REFRESH * 2, REFRESH), Some((REFRESH * 2, true)));
    }

    #[test]
    fn pauses_unknown_times_and_other_periods_are_not_counted() {
        let mut lateness = started(2, 11);
        assert_eq!(lateness.shown(12, 0, REFRESH), None);
        assert_eq!(lateness.shown(13, START + REFRESH * 4, REFRESH), None, "12 is unknown");
        assert_eq!(lateness.shown(14, START + REFRESH * 6, 0), None, "no refresh known");
        assert_eq!(lateness.shown(14, START * 9, REFRESH), None, "a pause");
        lateness.set_period(None, 14);
        assert_eq!(lateness.shown(15, START * 9 + REFRESH, REFRESH), None);
        lateness.set_period(Some(Duration::from_nanos(REFRESH)), 16);
        assert_eq!(lateness.shown(16, START * 9 + REFRESH * 2, REFRESH), None, "presented before");
        assert_eq!(lateness.shown(17, START * 9 + REFRESH * 3, REFRESH), None, "the first of this period");
        assert_eq!(lateness.shown(18, START * 9 + REFRESH * 4, REFRESH), Some((REFRESH, false)));
    }

    #[test]
    fn a_present_is_wanted_for_the_period_it_was_queued_in() {
        let mut lateness = Lateness::default();
        assert_eq!(lateness.wanted_refreshes(1, REFRESH), 1);
        lateness.set_period(Some(Duration::from_nanos(REFRESH * 2)), u32::MAX - 1);
        assert_eq!([u32::MAX - 1, u32::MAX, 0, 1].map(|id| lateness.wanted_refreshes(id, REFRESH)), [1, 2, 2, 2]);
        lateness.set_period(Some(Duration::from_nanos(REFRESH)), 1);
        assert_eq!([0, 1, 2, 3].map(|id| lateness.wanted_refreshes(id, REFRESH)), [2, 2, 1, 1]);
        assert_eq!(lateness.wanted_refreshes(3, 0), 1, "no refresh known");
    }

    const UNKNOWN: [u64; 2] = [0, u64::MAX];

    fn at_refresh(count: u64) -> u64 {
        START + REFRESH * count
    }

    fn screen_times(first_id: u32, presents: u32) -> ScreenTimes {
        let mut times = ScreenTimes::default();
        times.refresh_reported(REFRESH);
        (0..presents).for_each(|n| times.shown(first_id.wrapping_add(n), at_refresh(u64::from(n)), 1));
        times
    }

    #[test]
    fn every_present_is_counted_across_an_id_wrap() {
        let mut times = screen_times(u32::MAX - 100, 300);
        assert_eq!(times.take_held(), Held { shown: 300, repeated: 0, dropped: 0 });
        assert_eq!(times.take_held(), Held::default());
    }

    #[test]
    fn a_present_without_a_time_neither_repeats_nor_stops_the_clock() {
        let mut times = screen_times(1, 10);
        times.shown(11, UNKNOWN[0], 1);
        times.shown(12, UNKNOWN[1], 1);
        (13..400).for_each(|id| times.shown(id, at_refresh(u64::from(id) - 1), 1));
        assert_eq!(times.take_held(), Held { shown: 399, repeated: 0, dropped: 0 });
        assert!((times.panel_hz().unwrap() - 125.0).abs() < 1e-6);
    }

    #[test]
    fn a_rebuild_that_loses_reports_loses_no_count() {
        let mut times = screen_times(1, 10);
        times.shown(15, at_refresh(14 + 3), 1);
        assert_eq!(times.take_held(), Held { shown: 15, repeated: 3, dropped: 0 });
        times.shown(20, at_refresh(17 + 2), 1);
        assert_eq!(times.take_held(), Held { shown: 2, repeated: 0, dropped: 3 });
    }

    #[test]
    fn the_panel_rate_starts_nominal_and_becomes_the_measured_one() {
        let mut times = ScreenTimes::default();
        times.shown(1, START, 1);
        assert_eq!((times.panel_hz(), times.take_held()), (None, Held::default()));
        times.refresh_reported(8_333_333);
        assert!((times.panel_hz().unwrap() - 120.0).abs() < 0.01);
        (0..600u32).for_each(|n| times.shown(n + 2, START + (f64::from(n) * 1e9 / 119.25) as u64, 1));
        assert!((times.panel_hz().unwrap() - 119.25).abs() < 0.001);
        times.refresh_reported(0);
        assert!((times.panel_hz().unwrap() - 119.25).abs() < 0.001);
        times.refresh_reported(16_666_667);
        assert!((times.panel_hz().unwrap() - 60.0).abs() < 0.01);
    }
}
