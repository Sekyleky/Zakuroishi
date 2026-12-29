const MS: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Deadline {
    ideal: u64,
    show: u64,
    start: u64,
}

#[derive(Clone, Copy)]
struct Feedback {
    shown: u64,
    outstanding: u32,
}

fn deadline(
    now: u64,
    period: u64,
    refresh: u64,
    lead: u64,
    previous: Option<Deadline>,
    feedback: Option<Feedback>,
) -> Option<Deadline> {
    let phase = feedback.filter(|f| f.shown != 0 && f.shown <= now && f.outstanding <= 12)?;
    if !(4 * MS..=40 * MS).contains(&refresh) || refresh > period + period / 50 {
        return None;
    }

    let slot = |time: u64| phase.shown + time.saturating_sub(phase.shown) / refresh * refresh;
    let period = period.max(refresh);
    if let Some(last) = previous {
        let ideal = last.ideal + period;
        let next = slot(ideal + refresh / 2);
        let show = if next < last.show + refresh * 3 / 4 {
            next + refresh
        } else {
            next
        };
        if show > now {
            return Some(Deadline {
                ideal,
                show,
                start: show.saturating_sub(lead),
            });
        }
    }

    let tail = phase.shown + u64::from(phase.outstanding) * refresh;
    let earliest = (now + lead).max(tail + refresh);
    let show = slot(earliest + refresh - 1);
    Some(Deadline {
        ideal: show,
        show,
        start: show.saturating_sub(lead),
    })
}

fn adapt_lead(period: u64, refresh: u64, lead: u64, work: u64, ready: Option<u64>) -> (u64, bool) {
    let limit = period + refresh;
    if work > limit {
        return (lead, false);
    }
    let need = ready
        .unwrap_or(work + refresh / 2)
        .saturating_add(2 * MS)
        .clamp(4 * MS, limit);
    let floor = if ready.is_some() {
        lead.saturating_sub(100_000)
    } else {
        lead
    };
    (need.max(floor).min(limit), ready.is_some() && need <= lead)
}

#[cfg(target_os = "android")]
mod android {
    use super::{Deadline, Feedback, MS, adapt_lead, deadline};
    use ash::vk;
    use std::time::Duration;

    fn monotonic_ns() -> u64 {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
        if result == 0 {
            time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
        } else {
            0
        }
    }

    #[derive(Clone, Copy)]
    struct Submission {
        id: u32,
        queued: u64,
        started: Option<u64>,
        target: u64,
    }

    #[derive(Default)]
    pub(in crate::backend) struct PresentSchedule {
        phase: Option<(u32, u64)>,
        sent: [Option<Submission>; 32],
        refresh: u64,
        period: u64,
        lead: u64,
        late_with_headroom: u8,
        previous: Option<Deadline>,
        next: Option<Deadline>,
        active: Option<(Deadline, u64)>,
        ready_estimates: Vec<u64>,
        submit_delays: Vec<u64>,
    }

    impl PresentSchedule {
        pub(in crate::backend) fn cancel(&mut self) {
            if self.period != 0 {
                for sent in self.sent.iter_mut().flatten() {
                    sent.started = None;
                }
            }
            self.previous = None;
            self.next = None;
            self.active = None;
            self.period = 0;
            self.lead = 0;
            self.late_with_headroom = 0;
        }

        pub(in crate::backend) fn reset(&mut self) {
            self.cancel();
            self.phase = None;
            self.sent.fill(None);
            self.refresh = 0;
        }

        pub(in crate::backend) fn wait(
            &mut self,
            period: Duration,
            refresh: u64,
            last_id: u32,
        ) -> Option<Duration> {
            let now = monotonic_ns();
            let period = period.as_nanos() as u64;
            if self.period != period || self.refresh.abs_diff(refresh) > self.refresh / 20 {
                self.cancel();
            }
            self.active = None;
            self.refresh = refresh;
            self.period = period;
            let feedback = self.phase.map(|(id, shown)| Feedback {
                shown,
                outstanding: last_id.wrapping_sub(id),
            });
            if self.lead == 0 {
                self.lead = refresh + 6 * MS;
            }
            let next = self
                .next
                .filter(|next| next.show > now)
                .or_else(|| deadline(now, period, refresh, self.lead, self.previous, feedback));
            self.next = next;
            if next.is_none() {
                self.cancel();
            }
            next.map(|next| Duration::from_nanos(next.start.saturating_sub(now)))
        }

        pub(in crate::backend) fn begin(&mut self) -> bool {
            self.active = self.next.take().map(|next| (next, monotonic_ns()));
            self.active.is_some()
        }

        pub(in crate::backend) fn submitted(&mut self, id: u32) -> u64 {
            let queued = monotonic_ns();
            let active = self.active.take();
            let mut target = 0;
            if let Some((deadline, _)) = active {
                self.previous = Some(deadline);
                if queued < deadline.show {
                    target = deadline.show;
                }
            }
            self.sent[id as usize % self.sent.len()] = Some(Submission {
                id,
                queued,
                started: active.map(|(_, start)| start),
                target,
            });
            target.saturating_sub(self.refresh / 4)
        }

        pub(in crate::backend) fn shown(&mut self, shown: vk::PastPresentationTimingGOOGLE) {
            let actual = shown.actual_present_time;
            let index = shown.present_id as usize % self.sent.len();
            let Some(sent) = self.sent[index].filter(|sent| sent.id == shown.present_id) else {
                return;
            };
            self.sent[index] = None;
            if sent.queued == 0 || actual < sent.queued || actual - sent.queued > 1_000 * MS {
                return;
            }
            if self.phase.is_none_or(|(_, last)| actual > last) {
                self.phase = Some((shown.present_id, actual));
            }

            if self.submit_delays.len() < 2048 {
                self.submit_delays.push(actual - sent.queued);
            }
            let earliest = shown.earliest_present_time;
            let ready = earliest.checked_sub(shown.present_margin).filter(|&ready| {
                shown.present_margin != 0 && ready >= sent.queued && earliest <= actual
            });
            if let Some(ready) = ready.filter(|_| self.ready_estimates.len() < 2048) {
                self.ready_estimates.push(actual - ready);
            }

            let Some(started) = sent.started.filter(|_| self.period != 0) else {
                return;
            };
            let work = sent.queued.saturating_sub(started);
            let (lead, had_headroom) = adapt_lead(
                self.period,
                self.refresh,
                self.lead,
                work,
                ready.map(|ready| ready.saturating_sub(started)),
            );
            self.lead = lead;

            if sent.target != 0 && actual > sent.target + self.refresh / 2 && had_headroom {
                self.late_with_headroom += 1;
                if self.late_with_headroom == 2 {
                    self.previous = None;
                    self.next = None;
                    self.late_with_headroom = 0;
                }
            } else {
                self.late_with_headroom = 0;
            }
        }

        pub(in crate::backend) fn take_report(&mut self) -> String {
            let (ready_count, submit_count) =
                (self.ready_estimates.len(), self.submit_delays.len());
            let (ready_p50, ready_p95) = percentiles(&mut self.ready_estimates);
            let (submit_p50, submit_p95) = percentiles(&mut self.submit_delays);
            format!(
                "ready_to_shown_est_p50_ms={ready_p50:.2} ready_to_shown_est_p95_ms={ready_p95:.2} ready_samples={ready_count} submit_to_shown_p50_ms={submit_p50:.2} submit_to_shown_p95_ms={submit_p95:.2} submit_samples={submit_count} lead_ms={:.2}",
                self.lead as f64 / MS as f64
            )
        }
    }

    fn percentiles(samples: &mut Vec<u64>) -> (f64, f64) {
        if samples.is_empty() {
            return (f64::NAN, f64::NAN);
        }
        samples.sort_unstable();
        let at = |percent: usize| {
            samples[(samples.len() * percent).div_ceil(100) - 1] as f64 / MS as f64
        };
        let values = (at(50), at(95));
        samples.clear();
        values
    }
}

#[cfg(target_os = "android")]
pub(super) use android::PresentSchedule;

#[cfg(test)]
mod tests {
    use super::*;

    fn steady(period: u64, refresh: u64, refreshes_per_tick: u64) {
        let mut previous = None;
        let mut now = 110 * MS;
        let mut shown = 100 * MS;
        let lead = 12 * MS;
        for _ in 0..180 {
            let next = deadline(
                now,
                period,
                refresh,
                lead,
                previous,
                Some(Feedback {
                    shown,
                    outstanding: 0,
                }),
            )
            .unwrap();
            if let Some(last) = previous {
                assert_eq!(next.show - last.show, refreshes_per_tick * refresh);
            }
            assert_eq!(next.show - next.start, lead);
            assert!(next.start >= now);
            now = next.start + 9 * MS;
            previous = Some(next);
            shown = next.show.saturating_sub(refresh);
        }
    }

    #[test]
    fn steady_60() {
        steady(16_666_666, 16_666_666, 1);
    }

    #[test]
    fn sixty_on_120() {
        steady(16_666_666, 8_333_333, 2);
    }

    #[test]
    fn thirty_fps_cadence() {
        steady(33_333_332, 16_666_666, 2);
        steady(33_333_332, 8_333_333, 4);
    }

    #[test]
    fn one_slow_frame_keeps_the_next_open_slot() {
        let last = Deadline {
            ideal: 160 * MS,
            show: 160 * MS,
            start: 148 * MS,
        };
        let feedback = Feedback {
            shown: 144 * MS,
            outstanding: 1,
        };
        let next = deadline(
            165 * MS,
            16 * MS,
            16 * MS,
            12 * MS,
            Some(last),
            Some(feedback),
        )
        .unwrap();
        assert_eq!((next.show, next.start), (176 * MS, 164 * MS));
    }

    #[test]
    fn long_stutter_rebases_without_refilling_fifo() {
        let last = Deadline {
            ideal: 160 * MS,
            show: 160 * MS,
            start: 148 * MS,
        };
        let feedback = Feedback {
            shown: 144 * MS,
            outstanding: 1,
        };
        let now = 330 * MS;
        let next = deadline(now, 16 * MS, 16 * MS, 12 * MS, Some(last), Some(feedback)).unwrap();
        assert!(next.start >= now && next.start < now + 16 * MS);
        assert!(next.show < now + 12 * MS + 16 * MS);
    }

    #[test]
    fn a_rebase_gives_existing_fifo_entries_time_to_drain() {
        let feedback = Feedback {
            shown: 144 * MS,
            outstanding: 4,
        };
        let next = deadline(180 * MS, 16 * MS, 16 * MS, 12 * MS, None, Some(feedback)).unwrap();
        assert_eq!((next.show, next.start), (224 * MS, 212 * MS));
    }

    #[test]
    fn drifting_refresh_keeps_the_fractional_guest_cadence() {
        let period = 16_666_666;
        let lead = 12 * MS;
        let mut now = 100 * MS;
        let mut shown = 90 * MS;
        let mut previous = None;
        let mut first = None;
        for i in 0..180 {
            let refresh = 16_540_000 + i * 100;
            let feedback = Feedback {
                shown,
                outstanding: 1,
            };
            let next = deadline(now, period, refresh, lead, previous, Some(feedback)).unwrap();
            if let Some(last) = previous {
                assert!((refresh - MS..=2 * refresh + MS).contains(&(next.show - last.show)));
            }
            first.get_or_insert(next.ideal);
            now = next.start + 8 * MS;
            shown = next.show - refresh;
            previous = Some(next);
        }
        assert_eq!(previous.unwrap().ideal - first.unwrap(), 179 * period);
    }

    #[test]
    fn missing_feedback_disables_the_deadline() {
        assert!(deadline(100 * MS, 16 * MS, 16 * MS, 12 * MS, None, None).is_none());
        let stale = Feedback {
            shown: 10 * MS,
            outstanding: 13,
        };
        assert!(deadline(100 * MS, 16 * MS, 16 * MS, 12 * MS, None, Some(stale)).is_none());
        let slower_panel = Feedback {
            shown: 50 * MS,
            outstanding: 0,
        };
        assert!(
            deadline(
                100 * MS,
                16 * MS,
                32 * MS,
                12 * MS,
                None,
                Some(slower_panel)
            )
            .is_none()
        );
    }

    #[test]
    fn lead_increases_for_measured_work_and_recedes_slowly() {
        let period = 16 * MS;
        assert_eq!(
            adapt_lead(period, period, 12 * MS, 10 * MS, Some(14 * MS)),
            (16 * MS, false)
        );
        assert_eq!(
            adapt_lead(period, period, 16 * MS, 8 * MS, Some(10 * MS)),
            (16 * MS - 100_000, true)
        );
        assert_eq!(
            adapt_lead(period, period, 16 * MS, 30 * period, None),
            (16 * MS, false)
        );
        assert_eq!(
            adapt_lead(period, period, 16 * MS, 5 * MS, None),
            (16 * MS, false)
        );
    }
}
