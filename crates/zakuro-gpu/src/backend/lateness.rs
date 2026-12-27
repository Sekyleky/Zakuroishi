//! Whether each picture appeared when it should, from the times the display reports.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// Since the process started, while the display paces the frames: pictures measured, those shown
/// late (the one before stayed up half a refresh too long), and the longest time one stayed up.
pub static PACED_SHOWN: AtomicU64 = AtomicU64::new(0);
pub static PACED_LATE: AtomicU64 = AtomicU64::new(0);
pub static PACED_WORST_NS: AtomicU64 = AtomicU64::new(0);

/// A longer gap is a pause or a menu, not a frame. The benchmark's cadence uses the same limit.
const PAUSE_NS: u64 = 500_000_000;

#[derive(Default)]
pub(crate) struct Lateness {
    /// How long each picture should stay up, none while the display does not pace the frames.
    period: Option<Duration>,
    /// Pictures up to this one were presented under another period.
    from: u32,
    /// The last picture shown, and when.
    last: Option<(u32, u64)>,
}

impl Lateness {
    /// `presented` is the last picture handed over so far.
    pub fn set_period(&mut self, period: Option<Duration>, presented: u32) {
        if self.period != period {
            *self = Self { period, from: presented, last: None };
        }
    }

    /// Takes a report; the time since the picture before it, ns, and whether that was too long.
    pub fn shown(&mut self, id: u32, at: u64, refresh: u64) -> Option<(u64, bool)> {
        let period = self.period?.as_nanos() as u64;
        // 0 is Android's "unknown"; ids wrap
        if refresh == 0 || at == 0 || id.wrapping_sub(self.from) as i32 <= 0 {
            return None;
        }
        // in whole refreshes
        let hold = ((period + refresh / 2) / refresh).max(1) * refresh;
        self.last.replace((id, at))
            .filter(|&(before, _)| id.wrapping_sub(before) == 1)
            .map(|(_, before)| at.saturating_sub(before))
            .filter(|&gap| gap < PAUSE_NS)
            .map(|gap| (gap, gap > hold + refresh / 2))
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

    /// Pictures that stay up `refreshes`, the first shown at START.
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
        // a period a little off the panel's is still a whole number of its refreshes
        assert_eq!(lateness.shown(14, START + REFRESH * 7, REFRESH + 40_000), Some((REFRESH * 2, false)));
        // ids wrap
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
}
