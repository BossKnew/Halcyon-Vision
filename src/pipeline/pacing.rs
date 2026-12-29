//! Fixed-refresh feedback for a source pair occupying four or eight refreshes.
//! Keep submission time separate from the time the picture actually flipped.
use super::{RefreshGrid, fixed_burst};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct DriverRefresh {
    pub variable: bool,
    fixed_samples: u8,
    inactive_samples: u8,
    unconfirmed_samples: u8,
}

impl DriverRefresh {
    // Windowed VRR can alternate between active and inactive at successive
    // driver polls. Moving the 3x phases at each poll destabilizes the
    // queue. Use three stable samples for a fast return, but do not get
    // stuck if DXGI stops delivering a clock on the tearing path.
    pub fn observe(&mut self, active: Option<bool>, stable_grid: bool) {
        if active == Some(true) {
            self.variable = true;
            self.fixed_samples = 0;
            self.inactive_samples = 0;
            self.unconfirmed_samples = 0;
        } else if self.variable {
            self.fixed_samples = if stable_grid && active == Some(false) { self.fixed_samples + 1 } else { 0 };
            self.inactive_samples = if active == Some(false) { self.inactive_samples + 1 } else { 0 };
            self.unconfirmed_samples += 1;
            if self.fixed_samples >= 3 || self.inactive_samples >= 8 || self.unconfirmed_samples >= 12 {
                *self = Self::default();
            }
        }
    }
}

// Some drivers enable variable refresh in the foreground even when the
// application requests ordered flips. There is no evenly spaced display
// grid in that case. Time all phases from the filtered source clock and
// slew budget changes into the gap between groups, keeping 3x at thirds.
pub(super) fn variable_burst(
    first: Instant,
    period: Duration,
    factor: u32,
    previous: Option<Instant>,
    missed_input: bool,
) -> [Instant; 4] {
    let step = period / factor;
    let first = if let Some(last) = previous
        && !missed_input
    {
        let prediction = last + step;
        if prediction.max(first) - prediction.min(first) < period / 2 {
            first.clamp(prediction - step / 32, prediction + step / 16)
        } else {
            first
        }
    } else {
        first
    };
    std::array::from_fn(|i| first + period * i as u32 / factor)
}

struct Flip {
    id: u32,
    target: Instant,
    tick: Duration,
    hold: u32,
}

#[derive(Default)]
pub(super) struct ScanoutPacer {
    pending: Option<Flip>,
    last_target: Option<(u32, Instant)>,
    // Allow a single missed flip to offset upcoming clock corrections.
    // Never accumulate extra queue entries when the GPU is slow.
    carried: u32,
}

impl ScanoutPacer {
    pub fn submitted(&mut self, id: u32, due: Instant, tick: Duration, hold: u32) -> Instant {
        let target = due + tick / 2;
        self.pending = Some(Flip { id, target, tick, hold });
        target
    }

    pub fn confirm(
        &mut self,
        id: u32,
        interval: Option<(Instant, Duration)>,
        next: Option<Instant>,
    ) -> Option<Duration> {
        if self.pending.as_ref()?.id != id {
            return None;
        }
        let flip = self.pending.take()?;
        let previous = self.last_target.replace((id, flip.target));
        let (at, span) = interval?;
        let tick = flip.tick;
        // A compositor can keep every picture one refresh behind its target.
        // A deliberate fifth refresh for 59.94 Hz input then looks late too.
        // Only repay time beyond the planned gap between adjacent targets.
        let planned = previous
            .filter(|(prior, _)| prior.wrapping_add(1) == id)
            .map_or(Duration::ZERO, |(_, target)| flip.target.saturating_duration_since(target));
        let extra = span.saturating_sub(planned.max(tick * flip.hold));
        if self.carried != 0
            || at < flip.target + tick / 2
            || at > flip.target + tick * 5 / 2
            || extra < tick / 2
            || span > tick * (flip.hold + 2) + tick / 2
        {
            return None;
        }
        // An extra refresh may already be scheduled before the next image.
        let expected = at + tick * flip.hold;
        let next = next.unwrap_or(flip.target + tick * flip.hold - tick / 2);
        if next + tick >= expected {
            return None;
        }
        // A mode transition can cost two vblanks. Reclaim both only at
        // 2x, where the next image is still at least two refreshes away.
        self.carried = if flip.hold == 4 && extra >= tick * 3 / 2 && next + tick * 2 < expected { 2 } else { 1 };
        Some(tick * self.carried)
    }

    pub fn schedule(
        &mut self,
        first: Instant,
        period: Duration,
        factor: u32,
        previous: Option<Instant>,
        grid: Option<RefreshGrid>,
        missed_input: bool,
    ) -> [Instant; 4] {
        let Some((last, grid)) = previous.zip(grid) else {
            self.carried = 0;
            return fixed_burst(first, period, factor, previous, grid);
        };
        let tick = grid.period;
        let projected = grid.time(grid.next(last + period)) - tick / 2;
        let ideal = first + period * (factor - 1) / factor + tick / 2;
        let residual = projected.saturating_duration_since(ideal);
        // Release the correction one tick at a time as drift catches up.
        // A larger jump is a real budget change, not a delayed flip.
        let tolerance = tick * 3 / 4;
        if missed_input || residual > tolerance + tick * self.carried {
            self.carried = 0;
        }
        while self.carried > 0 && residual <= tolerance + tick * (self.carried - 1) {
            self.carried -= 1;
        }
        let first = first + tick * self.carried;
        let mut deadlines = fixed_burst(first, period, factor, previous, Some(grid));
        if factor == 2 && period.abs_diff(tick * 4) < tick / 2 {
            // At 59.94 -> 29.97 -> 59.94 on 120 Hz an occasional fifth
            // refresh is necessary. Spend it before the expensive midpoint.
            // Its original always follows two refreshes later, even after
            // re-anchoring or a missing input callback.
            deadlines[0] = deadlines[1] - tick * 2;
        } else if missed_input {
            // One missing callback is a real gap. Spread the unavoidable
            // wait across this pair without changing the nominal rate or
            // the next original's phase. Leave the first GPU job two more
            // refreshes since it cannot start during the missing callback.
            let end = deadlines[factor as usize - 1];
            let span = (end.saturating_duration_since(last).as_secs_f64() / tick.as_secs_f64()).round() as u32;
            if (10..=13).contains(&span) {
                let extra = span - 8;
                for i in 0..factor - 1 {
                    let rest = factor - 1 - i;
                    let normal = (8 * rest + factor / 2) / factor;
                    let padding = ((extra - 2) * rest + factor / 2) / factor;
                    deadlines[i as usize] = end - tick * (normal + padding);
                }
            }
        }
        deadlines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_driver_polls_do_not_switch_the_render_clock() {
        let mut driver = DriverRefresh::default();
        for i in 0..720 {
            driver.observe(Some(i % 2 == 0), i % 2 == 1);
            assert!(driver.variable);
        }
        driver.observe(None, false);
        for _ in 0..4 {
            driver.observe(Some(false), false);
        }
        for _ in 0..2 {
            driver.observe(Some(false), true);
        }
        assert!(driver.variable);
        driver.observe(Some(false), true);
        assert!(!driver.variable);
    }

    #[test]
    fn window_and_fullscreen_follow_activation_in_either_direction() {
        for window in [false, true] {
            for fullscreen in [false, true] {
                let mut driver = DriverRefresh::default();
                for active in [window, fullscreen, window, fullscreen, window] {
                    for _ in 0..3 {
                        driver.observe(Some(active), !active);
                    }
                    assert_eq!(driver.variable, active);
                }
            }
        }
    }

    #[test]
    fn losing_scanout_feedback_cannot_latch_variable_refresh_forever() {
        for (reading, limit) in [(None, 12), (Some(false), 8)] {
            let mut driver = DriverRefresh::default();
            driver.observe(Some(true), false);
            for _ in 1..limit {
                driver.observe(reading, false);
                assert!(driver.variable);
            }
            driver.observe(reading, false);
            assert!(!driver.variable);
            driver.observe(Some(true), false);
            assert!(driver.variable);
        }
    }

    #[test]
    fn variable_refresh_slews_between_pairs_and_uses_even_thirds() {
        let start = Instant::now();
        let period = Duration::from_micros(33_360);
        for m in 2..=4 {
            let step = period / m;
            let mut last = start;
            for delta in [0, 3000, 5000, 2000, 0] {
                let first = last + step + Duration::from_micros(delta);
                let times = variable_burst(first, period, m, Some(last), false);
                assert!(times[0] - last <= step + step / 16);
                for w in times[..m as usize].windows(2) {
                    assert_eq!(w[1] - w[0], step);
                }
                last = times[m as usize - 1];
            }
            let dropped = last + step + period / 2;
            assert_eq!(variable_burst(dropped, period, m, Some(last), true)[0], dropped);
        }
    }

    #[test]
    fn isolated_late_flip_is_absorbed_once_without_short_catchup() {
        let tick = Duration::from_micros(4167);
        let start = Instant::now();
        for factor in [2, 4] {
            let hold = 8 / factor;
            let mut pacer = ScanoutPacer::default();
            let due = start + tick * 5 - tick / 2;
            pacer.submitted(7, due, tick, hold);
            let late = Some((start + tick * 6, tick * (hold + 1)));
            let next = Some(due + tick * hold);
            assert_eq!(pacer.confirm(6, late, next), None);
            assert_eq!(pacer.confirm(7, late, next), Some(tick));
            pacer.submitted(8, due, tick, hold);
            assert_eq!(pacer.confirm(8, late, next), None);
            let mut previous = due + tick;
            for n in 0..160 {
                let grid = RefreshGrid { anchor: start + tick * (8 * n), period: tick, index: n * 8 };
                let first = grid.anchor + tick * (4 + hold) + tick / 125 * n;
                let plan = pacer.schedule(first, tick * 8, factor, Some(previous), Some(grid), false);
                for t in &plan[..factor as usize] {
                    assert_eq!(*t - previous, tick * hold);
                    previous = *t;
                }
            }
            assert_eq!(pacer.carried, 0);
        }
    }

    #[test]
    fn late_midpoint_at_120_hz_moves_the_original_and_the_following_pair_together() {
        let tick = Duration::from_nanos(8_333_333);
        let start = Instant::now();
        let mut pacer = ScanoutPacer::default();
        let grid = RefreshGrid { anchor: start, period: tick, index: u32::MAX - 2 };
        let first = start + tick * 2;
        let plan = pacer.schedule(first, tick * 4, 2, None, Some(grid), false);
        let target = pacer.submitted(100, plan[0], tick, 2);
        let displayed = target + tick;
        let shift = pacer.confirm(100, Some((displayed, tick * 3)), Some(plan[1])).unwrap();
        let original = plan[1] + shift;
        assert_eq!(pacer.submitted(101, original, tick, 2) - displayed, tick * 2);
        assert_eq!(pacer.confirm(101, Some((displayed + tick * 2, tick * 2)), None), None);
        let next = pacer.schedule(first + tick * 4, tick * 4, 2, Some(original), Some(grid), false);
        assert_eq!(next[0] - original, tick * 2);
        assert_eq!(next[1] - next[0], tick * 2);
    }

    #[test]
    fn fractional_capture_puts_only_the_necessary_extra_refresh_before_the_midpoint() {
        let tick = Duration::from_nanos(8_333_333);
        let start = Instant::now();
        for rate in [crate::video::Rate::FPS_60, crate::video::Rate::FPS_5994] {
            let period = rate.time(2);
            let mut pacer = ScanoutPacer::default();
            let mut previous = None;
            let mut extra = 0;
            for n in 0..=1000 {
                let arrival = start + period * n;
                let index = ((arrival - start).as_nanos() / tick.as_nanos()) as u32;
                let grid = RefreshGrid { anchor: start + tick * index, period: tick, index };
                let first = arrival + tick * 2 + tick / 12 * (n % 2);
                let plan = pacer.schedule(first, period, 2, previous, Some(grid), false);
                assert_eq!(plan[1] - plan[0], tick * 2);
                if let Some(last) = previous {
                    let gap = plan[0] - last;
                    assert!(gap == tick * 2 || gap == tick * 3);
                    extra += u32::from(gap == tick * 3);
                }
                previous = Some(plan[1]);
            }
            assert_eq!(extra, if rate == crate::video::Rate::FPS_60 { 0 } else { 4 });
        }
    }

    #[test]
    fn a_queued_clock_correction_only_repays_the_unplanned_refresh() {
        let start = Instant::now();
        let tick = Duration::from_micros(4167);
        for hold in [2, 4] {
            for additional in [0, 1] {
                let mut pacer = ScanoutPacer::default();
                let first = pacer.submitted(41, start, tick, hold);
                assert_eq!(first, start + tick / 2);
                assert_eq!(pacer.confirm(41, Some((first + tick, tick * hold)), None), None);
                let due = start + tick * (hold + 1);
                let target = pacer.submitted(42, due, tick, hold);
                let displayed = target + tick * (1 + additional);
                let span = displayed - (first + tick);
                let shift = pacer.confirm(42, Some((displayed, span)), Some(due + tick * hold));
                assert_eq!(shift, (additional == 1).then_some(tick));
            }
        }
    }

    #[test]
    fn mode_transition_can_consume_two_refreshes_at_two_x() {
        let mut pacer = ScanoutPacer::default();
        let tick = Duration::from_millis(4);
        let start = Instant::now();
        pacer.submitted(8, start, tick, 4);
        let shift = pacer.confirm(8, Some((start + tick * 5 / 2, tick * 6)), Some(start + tick * 4));
        assert_eq!(shift, Some(tick * 2));
    }

    #[test]
    fn queue_depth_or_a_planned_hold_does_not_shift_the_schedule() {
        let mut pacer = ScanoutPacer::default();
        let t = Duration::from_millis(4);
        let a = Instant::now();
        for (span, next) in [(4, 4), (5, 5), (9, 4)] {
            pacer.submitted(42, a, t, 4);
            assert_eq!(pacer.confirm(42, Some((a + t * 3 / 2, t * span)), Some(a + t * next)), None);
        }
    }

    #[test]
    fn a_lost_callback_keeps_the_original_and_does_not_bunch_outputs() {
        let tick = Duration::from_millis(4);
        let now = Instant::now();
        let grid = RefreshGrid { anchor: now, period: tick, index: 5 };
        for factor in [2, 3, 4] {
            let previous = now + tick / 2;
            let first = now + tick * 12 - tick * 8 * (factor - 1) / factor;
            let plan = ScanoutPacer::default().schedule(first, tick * 8, factor, Some(previous), Some(grid), true);
            assert_eq!(plan[factor as usize - 1], previous + tick * 12);
            for w in plan[..factor as usize].windows(2) {
                assert!(w[1] - w[0] >= tick * 2);
            }
        }
    }
}
