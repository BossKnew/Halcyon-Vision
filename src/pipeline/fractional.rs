//! Live VFG on a measured fixed refresh grid. Quantize absolute display
//! positions, carrying the rounding residual across successive originals.
use super::RefreshGrid;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Clock {
    last: Option<(Duration, u32, f64)>,
    error: f64,
}

#[derive(Clone, Copy)]
pub(super) struct Plan {
    // Original, generated positions, next original and its first successor.
    ticks: [u32; 6],
    count: usize,
    pub tick: Duration,
}

impl Clock {
    pub fn active(&self) -> bool {
        self.last.is_some()
    }

    pub fn next(&mut self, period: Duration, multiple: u32, grid: Option<RefreshGrid>) -> Option<Plan> {
        let Some(grid) = grid else {
            *self = Self::default();
            return None;
        };
        let span = period.as_secs_f64() / grid.period.as_secs_f64();
        let stride = span / f64::from(multiple);
        // Integer holds already have a low-latency DXGI path. Never invent
        // display slots when the selected output rate exceeds the screen.
        if !(2..=4).contains(&multiple)
            || !stride.is_finite()
            || stride < 1.0
            || (stride.round() <= 4. && (stride - stride.round()).abs() < 0.01)
        {
            *self = Self::default();
            return None;
        }
        if self
            .last
            .is_none_or(|(p, m, s)| m != multiple || p.abs_diff(period) > period / 64 || (span - s).abs() > 0.08)
        {
            self.error = 0.;
        }
        self.last = Some((period, multiple, span));
        let mut ticks = [0; 6];
        let count = multiple as usize;
        for (i, at) in ticks.iter_mut().enumerate().take(count + 2).skip(1) {
            *at = (self.error + stride * i as f64).round() as u32;
        }
        self.error += span - f64::from(ticks[count]);
        Some(Plan { ticks, count, tick: grid.period })
    }
}

impl Plan {
    pub fn fraction(self, index: u32) -> f32 {
        self.ticks[index as usize] as f32 / self.ticks[self.count] as f32
    }

    pub fn hold(self, phase: usize) -> u32 {
        let ticks = self.ticks[phase + 2] - self.ticks[phase + 1];
        // DXGI only accepts 1..4. Longer gaps use the software deadline.
        if ticks > 4 { 1 } else { ticks }
    }

    pub fn offset(self, phase: usize) -> Duration {
        self.tick * (self.ticks[phase + 1] - self.ticks[1])
    }

    pub fn uniform(self) -> bool {
        (1..self.count).all(|i| self.ticks[i] * self.count as u32 == self.ticks[self.count] * i as u32)
    }

    pub fn deadlines(self, grid: RefreshGrid, first: Instant, previous: Option<Instant>) -> [Instant; 4] {
        // Follow the previous original when the deadline is still reachable.
        // After a load step re-anchor the group, never one interpolation alone.
        let step = self.tick;
        let target = previous
            .map(|last| last + step * self.ticks[1])
            .filter(|&at| at + step / 2 >= first && at <= first + step * 3 / 2)
            .unwrap_or(first + step / 2);
        let due = grid.time(grid.next(target)) - step / 2;
        std::array::from_fn(|i| due + self.offset(i.min(self.count - 1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_integer_rates_keep_the_source_clock_and_real_motion_positions() {
        for hz in [100., 120., 144., 165., 180., 200., 240., 360.] {
            for source in [23.976, 25., 29.97, 30., 50., 59.94, 60.] {
                for m in 2..=4 {
                    let grid = RefreshGrid {
                        period: Duration::from_secs_f64(1. / hz),
                        index: u32::MAX - 1,
                        anchor: Instant::now(),
                    };
                    let period = Duration::from_secs_f64(1. / source);
                    let mut clock = Clock::default();
                    let mut total = 0;
                    for i in 1..=1000 {
                        let Some(plan) = clock.next(period, m, Some(grid)) else { break };
                        total += plan.ticks[m as usize];
                        let exact = period.as_secs_f64() / grid.period.as_secs_f64();
                        assert!((total as f64 - i as f64 * exact).abs() <= 0.50001);
                        let times = plan.deadlines(grid, grid.anchor + grid.period * 3, None);
                        for j in 1..m as usize {
                            assert!(times[j] > times[j - 1]);
                            assert!((1..=4).contains(&plan.hold(j)));
                            assert!((0.0..1.0).contains(&plan.fraction(j as u32)));
                        }
                    }
                    assert!(clock.next(period, m, None).is_none() && !clock.active());
                }
            }
        }
    }

    #[test]
    fn distributes_twelve_refreshes_across_five_outputs_and_handles_wraparound() {
        let grid = RefreshGrid { period: Duration::from_nanos(6_944_444), index: u32::MAX, anchor: Instant::now() };
        let mut clock = Clock::default();
        let mut last = None;
        let mut sum = 0;
        for _ in 0..5 {
            let p = clock.next(Duration::from_nanos(33_333_333), 2, Some(grid)).unwrap();
            for i in 1..=2 {
                let gap = p.ticks[i] - p.ticks[i - 1];
                if let Some(expected) = last {
                    assert_eq!(gap, expected);
                }
                assert!((2..=3).contains(&gap));
                last = Some(p.hold(i - 1));
                sum += gap;
            }
        }
        assert_eq!(sum, 24);
    }
}
