//! Native fixed-refresh preview. Start all GPU work immediately, and only
//! defer the flip when the source is straddling a refresh boundary.
use super::{DisplaySync, Engine, OutputTime, ReflexMode, RefreshGrid, Slot, duration_percentile, vfg_sync_interval};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const WINDOW: usize = 24;

// At higher pixel counts the longer upload can occupy the display queue
// through a latch. Keep the original split submission and timing policy.
fn low_latency_format(format: super::VideoFormat) -> bool {
    !format.is_hdr() && u64::from(format.width) * u64::from(format.height) <= 1920 * 1080
}

#[derive(Clone, Copy)]
pub(super) struct Plan {
    pub target: Instant,
    pub release: Instant,
    pub refresh: u32,
    pub delay: Duration,
    ready: u32,
}

#[derive(Default)]
pub(super) struct Clock {
    anchor: Option<OutputTime>,
    smoothed_upload: Option<Duration>,
    direct: Option<bool>,
    upload: VecDeque<Duration>,
    work: VecDeque<Duration>,
    pending: VecDeque<(u32, u32)>,
    lag: VecDeque<u32>,
    last: Option<(u32, u32)>,
    stride: u32,
    pressure: u32,
}

impl Clock {
    pub fn smooth_upload(&mut self, gpu: Duration) {
        self.smoothed_upload = Some(self.smoothed_upload.map_or(gpu, |old| (old * 3 + gpu) / 4));
    }

    pub fn select_upload(&mut self, direct: bool) {
        if self.direct.replace(direct) != Some(direct) {
            // CPU direct writes and GPU-staged copies account for different
            // fractions of the work. Relearn before intentionally waiting.
            self.upload.clear();
            self.work.clear();
            self.pressure = 0;
        }
    }

    pub fn upload(&mut self, direct: bool, gpu: Duration) {
        if self.direct != Some(direct) {
            return;
        }
        if self.upload.len() == 3 {
            self.upload.pop_front();
        }
        self.upload.push_back(gpu);
    }

    fn gpu_cost(&self) -> Duration {
        if self.direct.is_none() {
            return self.smoothed_upload.unwrap_or_default();
        }
        if self.upload.is_empty() { Duration::ZERO } else { duration_percentile::<3>(&self.upload, 50) }
    }

    fn predict(
        &mut self,
        source: OutputTime,
        period: Duration,
        now: Instant,
        grid: RefreshGrid,
        margin: Duration,
    ) -> Option<Plan> {
        let tick = grid.period;
        let stride = vfg_sync_interval(period, 1.0 / tick.as_secs_f64());
        if stride == 1 || now.saturating_duration_since(source.arrival) >= period {
            *self = Self::default();
            return None;
        }
        if self.stride != stride {
            *self = Self {
                stride,
                anchor: Some(source),
                smoothed_upload: self.smoothed_upload,
                direct: self.direct,
                upload: std::mem::take(&mut self.upload),
                ..Self::default()
            };
            return None;
        }
        let prior = self.anchor.replace(source)?;
        let expected = prior.arrival + period;
        let drift = source.arrival.max(expected) - source.arrival.min(expected);
        if !source.pts.checked_sub(prior.pts).is_some_and(|gap| gap.abs_diff(period) <= period / 4)
            || drift >= period / 2
        {
            *self = Self { stride, anchor: Some(source), ..Self::default() };
            return None;
        }
        let anchor = if source.arrival < expected { expected - drift / 8 } else { expected + drift / 8 };
        self.anchor = Some(OutputTime { arrival: anchor, ..source });

        // CPU submission has already elapsed. Sample before any deliberate
        // wait so a deferred flip cannot feed back into the work estimate.
        let ready = now + margin + self.gpu_cost().min(tick);
        if self.work.len() == WINDOW {
            self.work.pop_front();
        }
        self.work.push_back(ready.saturating_duration_since(anchor));

        let mut delays = [0u32; 16];
        let n = self.lag.len();
        for (i, d) in self.lag.iter().enumerate() {
            delays[i] = *d;
        }
        let lag = if n > 0 { *delays[..n].select_nth_unstable(n / 2).1 } else { 0 };
        // Do not react to a single late flip or turn a constant compositor
        // delay into an extra hold. Only protect a boundary the recent work
        // budget straddles, keeping a short escape path for a new input.
        let mut release = now;
        if self.work.len() >= 8 && n >= 4 && self.pressure >= 24 && lag <= 1 {
            let budget = duration_percentile::<WINDOW>(&self.work, if self.direct.is_some() { 65 } else { 75 });
            let edge = grid.time(grid.next(now));
            let after = edge + margin.min(tick / 16);
            if edge > now
                && edge <= anchor + budget
                && ready <= edge + margin
                && after <= now + tick * 3 / 8
                && after + tick / 4 < source.arrival + period
            {
                release = after;
            }
        }
        let index = grid.next(ready.max(release));
        let refresh = index.wrapping_add(lag);
        Some(Plan { target: grid.time(refresh), release, refresh, delay: release - now, ready: index })
    }

    pub fn submitted(&mut self, id: u32, plan: Plan) {
        if self.pending.len() == 4 {
            self.pending.pop_front();
        }
        self.pending.push_back((id, plan.ready));
    }

    pub fn confirm(&mut self, id: u32, refresh: u32) {
        let Some(pos) = self.pending.iter().position(|&(key, _)| key == id) else { return };
        let ready = self.pending[pos].1;
        self.pending.drain(..=pos);
        if let Some((previous_id, previous_refresh)) = self.last.replace((id, refresh))
            && previous_id.wrapping_add(1) == id
        {
            let span = refresh.wrapping_sub(previous_refresh);
            if span.abs_diff(self.stride) == 1 {
                self.pressure = (self.pressure + 16).min(72);
            } else if span == self.stride {
                self.pressure = self.pressure.saturating_sub(1);
            } else {
                self.pressure = 0;
            }
        } else {
            self.pressure = 0;
        }
        let lag = (refresh.wrapping_sub(ready) as i32).clamp(0, 2) as u32;
        if self.lag.len() == 16 {
            self.lag.pop_front();
        }
        self.lag.push_back(lag);
    }
}

impl Engine {
    pub(super) fn reset_preview(&mut self) {
        self.preview = Clock::default();
        if let Some(slot) = self.slots.front_mut()
            && slot.preview.take().is_some()
        {
            // Keep a prepared back buffer and release it without a stale wait.
            slot.due = Instant::now();
        }
    }

    pub(super) fn native_preview(&self) -> bool {
        self.live_source
            && self.native_pacing
            && !self.settings.generation_enabled
            && !self.requested.generation_enabled
            && self.pair.is_none()
            && self.xess.is_none()
            && self.settings.display_sync == DisplaySync::Vsync
            && !self.driver_refresh.variable
            && !self.metrics.value.driver_vrr.is_some_and(|status| status.active)
            && !matches!(self.settings.reflex, ReflexMode::On | ReflexMode::Boost)
            && self.metrics.value.simulated_display_hz.is_none()
    }

    pub(super) fn low_latency_preview(&self) -> bool {
        self.native_preview() && self.format.is_some_and(low_latency_format)
    }

    pub(super) fn schedule_preview(&mut self, slot: &mut Slot, now: Instant) {
        if !self.native_preview() || slot.redraw || slot.previous.is_some() || slot.reference.discontinuity {
            self.preview = Clock::default();
            return;
        }
        let Some((format, grid)) = self.format.zip(self.metrics.fixed_grid(now)) else {
            self.preview = Clock::default();
            return;
        };
        let period = format.rate.time(self.dedup_mode(format).stride().unwrap_or(1).into());
        // A prepared buffer needs only Present. A long wake during an old
        // upload must not make a ready frame wait through a fresh latch.
        let mut margin = self.margins().cutoff;
        if slot.prepared.is_some() {
            margin = margin.min(grid.period / 8);
        }
        if let Some(plan) = self.preview.predict(slot.reference.clock, period, now, grid, margin) {
            slot.due = plan.release;
            slot.preview = Some(plan);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_millis(8);
    const MARGIN: Duration = Duration::from_micros(500);

    fn source(start: Instant, n: u32, stride: u32) -> OutputTime {
        let pts = TICK * (n * stride);
        OutputTime { pts, arrival: start + pts }
    }

    fn grid(start: Instant) -> RefreshGrid {
        RefreshGrid { anchor: start, period: TICK, index: u32::MAX - 8 }
    }

    #[test]
    fn larger_and_hdr_inputs_keep_the_split_preview_policy() {
        use crate::video::{PixelFormat, Rate, Transfer, VideoFormat};
        let hd = VideoFormat {
            width: 1920,
            height: 1080,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Transfer::Sdr,
        };
        assert!(low_latency_format(hd));
        assert!(!low_latency_format(VideoFormat { width: 3840, height: 2160, ..hd }));
        assert!(!low_latency_format(VideoFormat { transfer: Transfer::Hlg, ..hd }));
        let mut clock = Clock::default();
        clock.smooth_upload(TICK);
        clock.smooth_upload(TICK * 2);
        assert_eq!(clock.gpu_cost(), TICK * 5 / 4);
        let start = Instant::now();
        clock.predict(source(start, 0, 2), TICK * 2, start, grid(start), MARGIN);
        assert_eq!(clock.gpu_cost(), TICK * 5 / 4);
    }

    #[test]
    fn isolated_gpu_spikes_do_not_move_the_estimate_across_an_upload_switch() {
        let mut clock = Clock::default();
        clock.select_upload(true);
        for sample in [MARGIN, MARGIN, TICK] {
            clock.upload(true, sample);
        }
        assert_eq!(clock.gpu_cost(), MARGIN);
        clock.upload(true, TICK);
        assert_eq!(clock.gpu_cost(), TICK);
        clock.work.push_back(TICK);
        clock.pressure = 60;
        clock.select_upload(false);
        clock.upload(true, TICK); // Last direct receipt arrived after the switch.
        assert_eq!(clock.gpu_cost(), Duration::ZERO);
        assert!(clock.work.is_empty());
        assert_eq!(clock.pressure, 0);
        clock.upload(false, TICK / 4);
        assert_eq!(clock.gpu_cost(), TICK / 4);
    }

    #[test]
    fn a_constant_compositor_offset_changes_only_the_prediction() {
        let start = Instant::now();
        for stride in 2..=4 {
            let mut clock = Clock::default();
            for n in 0..80 {
                let frame = source(start, n, stride);
                let now = frame.arrival + TICK / 4;
                let plan = clock.predict(frame, TICK * stride, now, grid(start), MARGIN);
                if n == 0 {
                    assert!(plan.is_none());
                    continue;
                }
                let plan = plan.unwrap();
                assert_eq!(plan.release, now);
                if n > 1 {
                    assert_eq!(plan.target, frame.arrival + TICK * 2);
                }
                clock.submitted(n, plan);
                clock.confirm(n, plan.ready.wrapping_add(1));
            }
            assert_eq!(clock.pressure, 0);
            assert_eq!(clock.work.len(), WINDOW);
            assert_eq!(clock.lag.len(), 16);
        }
    }

    #[test]
    fn repeated_late_then_early_pairs_guard_only_the_early_latch() {
        let start = Instant::now();
        let mut clock = Clock::default();
        let grid = grid(start);
        let mut previous = None;
        let mut guarded = 0;
        for n in 0..40 {
            let frame = source(start, n, 2);
            let early = n % 2 == 0;
            let now = frame.arrival + if early { TICK * 3 / 4 } else { TICK };
            let Some(plan) = clock.predict(frame, TICK * 2, now, grid, MARGIN) else { continue };
            if plan.release > now {
                guarded += 1;
                assert!(early);
                assert!(plan.delay <= TICK * 3 / 8);
                assert!(plan.release + TICK / 4 < frame.arrival + TICK * 2);
            }
            // Simulate a flip on the first eligible refresh, plus one
            // refresh of composition latency. Refresh ids wrap in this test.
            let actual = grid.next(plan.release.max(now + MARGIN)).wrapping_add(1);
            if n >= 10 {
                assert_eq!(actual.wrapping_sub(previous.unwrap()), 2);
            }
            clock.submitted(n, plan);
            clock.confirm(n, actual);
            previous = Some(actual);
        }
        assert!(guarded > 0);
    }

    #[test]
    fn identical_60hz_input_at_64_refresh_phases() {
        // Idealized fixed compositor. Only the time of Present differs
        // between the two paths. This is a regression test, not a GPU timer.
        let tick = Duration::from_nanos(8_333_333);
        let period = tick * 2;
        let gpu = Duration::from_micros(400);
        let start = Instant::now();
        let mut off = [0; 2];
        let mut intervals = 0;
        let mut later = 0;
        for phase in 0..64 {
            let grid = RefreshGrid { anchor: start, period: tick, index: 0 };
            let mut clock = Clock::default();
            let mut last = [0; 2];
            let mut seed = 7u32;
            for n in 0..300 {
                // The same +/- 1 ms callback jitter at each phase.
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let pts = period * n;
                let arrival = start + pts + tick * phase / 64 + Duration::from_micros(u64::from(seed % 2001));
                let now = arrival + Duration::from_micros(2500);
                let ready = now + gpu + MARGIN;
                clock.select_upload(true);
                clock.upload(true, gpu);
                let plan = clock.predict(OutputTime { pts, arrival }, period, now, grid, MARGIN);
                let release = plan.map_or(now, |p| p.release);
                assert!((now..=now + tick * 3 / 8).contains(&release));
                let shown = [grid.next(ready) + 1, grid.next(ready.max(release + MARGIN)) + 1];
                if let Some(plan) = plan {
                    clock.submitted(n, plan);
                    clock.confirm(n, shown[1]);
                }
                if n >= 60 {
                    intervals += 1;
                    for i in 0..2 {
                        off[i] += u32::from(shown[i] - last[i] != 2);
                    }
                    assert!(shown[1] - shown[0] <= 1);
                    later += u32::from(shown[1] > shown[0]);
                }
                last = shown;
            }
        }
        eprintln!("native phase sweep: {intervals} intervals, off={off:?}, one refresh later={later}");
        assert!(off[1] < off[0]);
        assert!(later * 10 < intervals);
    }

    #[test]
    fn discontinuity_overload_and_fractional_output_do_not_inherit_a_hold() {
        let start = Instant::now();
        for period in [TICK, TICK * 12 / 5, TICK * 5] {
            let mut clock = Clock::default();
            for n in 0..10 {
                let frame = OutputTime { pts: period * n, arrival: start + period * n };
                assert!(clock.predict(frame, period, frame.arrival, grid(start), MARGIN).is_none());
            }
        }
        let mut clock = Clock::default();
        clock.select_upload(true);
        clock.upload(true, TICK / 8);
        for n in 0..8 {
            let frame = source(start, n, 2);
            if let Some(plan) = clock.predict(frame, TICK * 2, frame.arrival, grid(start), MARGIN) {
                clock.submitted(n, plan);
            }
        }
        assert_eq!(clock.pending.len(), 4);
        clock.confirm(1, 7);
        assert!(clock.lag.is_empty());
        clock.confirm(6, 10);
        assert_eq!(clock.pending.len(), 1);
        let gap = source(start, 12, 2);
        assert!(clock.predict(gap, TICK * 2, gap.arrival, grid(start), MARGIN).is_none());
        assert!(clock.pending.is_empty() && clock.lag.is_empty() && clock.work.is_empty());
        let slow = source(start, 13, 2);
        assert!(clock.predict(slow, TICK * 2, slow.arrival + TICK * 2, grid(start), MARGIN).is_none());
        assert!(clock.anchor.is_none());
    }
}
