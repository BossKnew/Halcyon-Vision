use std::{collections::VecDeque, time::Duration};

// Time from capture to the latest required GPU result, referred back to
// the first interpolation. Each source pair has one vote, even at 4x or
// when Boost batches phases. No GPU model or resolution is assumed.
#[derive(Default)]
pub(super) struct BurstBudget {
    samples: VecDeque<(u64, Duration)>,
    current: Option<Duration>,
    slack: u32,
    upload: Option<Duration>,
    gpu: Option<Duration>,
}

impl BurstBudget {
    const WINDOW: usize = 64;

    pub(super) fn uploaded(&mut self, cost: Duration) {
        // Budget the synchronous part only. The previous prepared image
        // can flip while the GPU is still processing the new texture.
        let cost = cost.min(Duration::from_millis(5));
        self.upload =
            Some(self.upload.map_or(cost, |old| if cost > old { (old + cost) / 2 } else { (old * 15 + cost) / 16 }));
    }

    pub(super) fn gpu_upload(&mut self, duration: Duration) {
        self.gpu = Some(self.gpu.map_or(duration, |prior| {
            if duration > prior { (prior + duration) / 2 } else { (prior * 15 + duration) / 16 }
        }));
    }

    pub(super) fn pending_margin(&self, tick: Duration) -> Duration {
        // Commands ahead of a pending blit can delay it. Once prepared,
        // only the synchronous CPU part can delay its flip.
        (self.upload_margin(tick) + self.gpu.unwrap_or_default()).min(tick)
    }

    pub(super) fn upload_margin(&self, tick: Duration) -> Duration {
        let cost = self.upload.unwrap_or(Duration::from_micros(2400));
        (cost + tick / 6).clamp(tick / 4, tick)
    }

    pub(super) fn observe(&mut self, sequence: u64, elapsed: Duration) {
        if let Some((last, cost)) = self.samples.back_mut()
            && sequence == *last
        {
            *cost = (*cost).max(elapsed);
            return;
        }
        if self.samples.len() == Self::WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back((sequence, elapsed));
    }

    // Only the last interpolation and its original may carry across
    // callbacks. Shrink available lookahead when that carry is occupied.
    pub(super) fn lead(
        &mut self,
        period: Duration,
        multiplier: u32,
        tick: Duration,
        occupied: Duration,
        guard: Duration,
    ) -> Duration {
        let interval = period / multiplier;
        // A free queue can absorb one delayed flip on a multi-phase pair.
        // Take that allowance away as soon as a previous phase carries over.
        let recovery = if multiplier > 2 { tick.saturating_sub(occupied) } else { Duration::ZERO };
        let queue = interval * 2 + recovery;
        let cost = self.upload.unwrap_or(tick / 2).min(interval);
        let reserve = guard.min(interval / 2) + occupied.min(interval / 2);
        let cap = queue.saturating_sub(reserve).max(interval);
        let floor = (cost + guard).min(interval);
        let prior = self.current.unwrap_or(interval + cost + guard).clamp(floor, cap);
        let count = self.samples.len();
        if count < 12 {
            return prior;
        }
        let mut costs = [Duration::ZERO; Self::WINDOW];
        for (dst, &(_, value)) in costs.iter_mut().zip(&self.samples) {
            *dst = value;
        }
        let tail = (count * 95).div_ceil(100) - 1;
        let estimate = *costs[..count].select_nth_unstable(tail).1;
        // On a sudden load increase do not wait for the whole window. Require
        // two high readings so a single delayed callback cannot move the grid.
        let recent = self.samples.iter().rev().take(2).map(|&(_, d)| d).min().unwrap();
        // Measure in wall time. Rounding a three-way split to the nearest
        // refresh adds up to a third of a tick to the first picture.
        let rounding = if multiplier == 3 { tick / 3 } else { Duration::ZERO };
        let margin = (tick * 3 / 4 + guard).saturating_sub(rounding).min(interval / 2);
        let target = (estimate.max(recent) + margin).clamp(floor, cap);
        let next = if self.current.is_none() {
            target
        } else if target > prior + tick / 4 {
            self.slack = 0;
            target.min(prior + tick)
        } else if target + tick / 2 < prior {
            self.slack += 1;
            if self.slack >= 24 {
                self.slack = 0;
                target.max(prior - tick)
            } else {
                prior
            }
        } else {
            self.slack = 0;
            prior
        };
        self.current = Some(next);
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_guard_follows_copy_cost_but_never_holds_for_more_than_one_tick() {
        let tick = Duration::from_micros(4167);
        let mut budget = BurstBudget::default();
        for _ in 0..32 {
            budget.uploaded(Duration::from_micros(400));
        }
        assert!(budget.upload_margin(tick) < tick / 3);
        let ready = budget.upload_margin(tick);
        budget.gpu_upload(tick);
        assert_eq!(budget.pending_margin(tick), tick);
        assert_eq!(budget.upload_margin(tick), ready);
        for _ in 0..64 {
            budget.gpu_upload(Duration::from_micros(80));
        }
        assert!(budget.pending_margin(tick) < tick / 3);
        for _ in 0..3 {
            budget.uploaded(Duration::from_millis(5));
        }
        assert_eq!(budget.upload_margin(tick), tick);
        for _ in 0..64 {
            budget.uploaded(Duration::from_micros(400));
        }
        assert!(budget.upload_margin(tick) < tick / 3);
    }

    #[test]
    fn readiness_tracks_load_without_chasing_isolated_spikes() {
        let tick = Duration::from_micros(4167);
        for multiplier in [3, 4] {
            let mut budget = BurstBudget::default();
            let mut sample = |id, ms| {
                budget.observe(id, Duration::from_millis(ms));
                budget.lead(tick * 8, multiplier, tick, Duration::ZERO, tick / 3)
            };
            for i in 0..64 {
                sample(i, 6);
            }
            let fast = sample(64, 6);
            assert!(fast < tick * 5 / 2);
            assert_eq!(sample(65, 100), fast);
            assert_eq!(sample(66, 6), fast);
            for i in 67..76 {
                sample(i, 17);
            }
            let slow = sample(76, 17);
            assert!(slow >= fast + tick * 3 / 2);
            for i in 77..97 {
                assert_eq!(sample(i, 6), slow);
            }
            for i in 97..250 {
                sample(i, 6);
            }
            assert!(sample(250, 6).abs_diff(fast) <= tick / 2);
            for i in 251..320 {
                assert!(sample(i, 120) <= (tick * 8 / multiplier) * 2 + tick - tick / 3);
            }
        }
    }

    #[test]
    fn two_x_releases_unused_headroom_and_reserves_time_for_a_slower_adapter() {
        let tick = Duration::from_micros(4167);
        let mut budget = BurstBudget::default();
        for (id, ms) in (0..100).zip([13; 100]) {
            budget.observe(id, Duration::from_millis(ms));
            budget.lead(tick * 8, 2, tick, Duration::ZERO, tick / 3);
        }
        let fast = budget.lead(tick * 8, 2, tick, Duration::ZERO, tick / 3);
        assert!((tick * 4..tick * 5).contains(&fast));
        for id in 100..115 {
            budget.observe(id, Duration::from_millis(22));
            budget.lead(tick * 8, 2, tick, Duration::ZERO, tick / 3);
        }
        assert!(budget.lead(tick * 8, 2, tick, Duration::ZERO, tick / 3) > tick * 6);
    }

    #[test]
    fn carry_and_upload_limit_the_remaining_pair_budget() {
        let tick = Duration::from_millis(5);
        let mut b = BurstBudget::default();
        for id in 0..64 {
            b.observe(id, tick * 10);
        }
        let free = b.lead(tick * 8, 3, tick, Duration::ZERO, tick / 4);
        let busy = b.lead(tick * 8, 3, tick, tick * 2, tick / 4);
        assert!(busy < free && busy <= tick * 4);
    }

    #[test]
    fn slow_last_phase_counts_once_per_pair() {
        let mut budget = BurstBudget::default();
        let tick = Duration::from_millis(4);
        for id in 0..64 {
            for cost in [5, 12, 9] {
                budget.observe(id, Duration::from_millis(cost));
            }
        }
        assert_eq!(budget.samples.len(), 64);
        assert!(budget.lead(tick * 8, 4, tick, Duration::ZERO, tick / 3) >= Duration::from_millis(12));
    }
}
