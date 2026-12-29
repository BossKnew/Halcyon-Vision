//! Per-session timing, in wall-clock units. No device identifiers or saved timings.
use super::RefreshGrid;
use std::time::{Duration as D, Instant};

#[derive(Default)]
struct Tail {
    samples: [D; 32],
    pos: usize,
    count: usize,
    estimate: Option<D>,
}

impl Tail {
    fn push(&mut self, cost: D) {
        self.samples[self.pos] = cost;
        self.pos = (self.pos + 1) % self.samples.len();
        self.count = (self.count + 1).min(self.samples.len());
        if self.count >= 8 && self.pos.is_multiple_of(4) {
            let mut data = self.samples;
            let n = (self.count * 9).div_ceil(10) - 1;
            self.estimate = Some(*data[..self.count].select_nth_unstable(n).1);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Margins {
    pub lead: D,
    pub post: D,
    pub retry: D,
    pub cutoff: D,
}

#[derive(Default)]
pub(super) struct DisplayCost {
    wake: Tail,
    preblit: Tail,
    submit: Tail,
}

impl DisplayCost {
    pub fn wake(&mut self, late: D) {
        self.wake.push(late);
    }
    pub fn preblit(&mut self, elapsed: D) {
        self.preblit.push(elapsed);
    }
    pub fn submit(&mut self, elapsed: D) {
        self.submit.push(elapsed);
    }

    pub fn margins(&self, tick: D) -> Margins {
        // Exclude deliberate VSync waits and bound single delayed callbacks.
        let wake = self.wake.estimate.unwrap_or(tick / 32).min(tick / 6);
        let draw = self.preblit.estimate.unwrap_or(tick / 16).min(tick / 5);
        let submit = self.submit.estimate.unwrap_or(tick / 32).min(tick / 8);
        let cutoff = (wake + submit + tick / 32).clamp(tick / 16, tick / 4);
        Margins {
            lead: (cutoff + draw + tick / 16).clamp(tick / 8, tick / 3),
            retry: (wake + tick / 32).clamp(tick / 48, tick / 6),
            post: (wake + submit).clamp(tick / 24, tick / 6),
            cutoff,
        }
    }
}

// Count only consecutive, identified scanouts. A three-refresh hold followed
// by a one-refresh catch-up means the same latch is being missed repeatedly.
// Recover once as a whole group, not by moving just one interpolation.
#[derive(Default)]
pub(super) struct QuarterFeedback {
    last: Option<(u32, u32)>,
    recent: u32,
    reserve: u32,
}

impl QuarterFeedback {
    pub fn receipt(&mut self, id: u32, refresh: u32) {
        let prev = self.last.replace((id, refresh));
        let Some((_, at)) = prev.filter(|(last, _)| id.wrapping_sub(*last) == 1) else {
            self.recent = 0;
            return;
        };
        self.recent = self.recent.saturating_sub(1);
        self.reserve = self.reserve.saturating_sub(1);
        if refresh.wrapping_sub(at) == 3 {
            if self.recent > 0 {
                self.reserve = 360;
            }
            self.recent = 96;
        }
    }

    pub fn first_phase(&self, ready: D, tick: D) -> D {
        // Grid rounding can already add almost one refresh. Bound the
        // correction inside the existing lookahead, not on top of it.
        let extra = tick * self.reserve.min(96) / 128;
        (ready.clamp(tick / 2, tick * 5 / 4) + extra).min(tick * 3 / 2)
    }
}

#[derive(Default)]
pub(super) struct FileTiming {
    decode: Tail,
    upload: Tail,
    first: Tail,
    flow: Tail,
    reserve: Option<D>,
    phase: Option<D>,
    pressure: bool,
}

impl FileTiming {
    pub fn decoded(&mut self, late: D) {
        self.decode.push(late);
    }
    pub fn uploaded(&mut self, elapsed: D) {
        self.upload.push(elapsed);
    }
    pub fn generated(&mut self, elapsed: D) {
        self.first.push(elapsed);
    }
    pub fn flow(&mut self, elapsed: D) {
        self.flow.push(elapsed);
    }

    // Cost of producing G1, followed by the real time from G1 to the original.
    // Wall-clock PTS already includes playback speed. The upload GPU work and
    // first inference can overlap, so never add the same transfer twice.
    pub fn lookahead(&mut self, period: D, factor: u32, margin: D) -> D {
        let interval = period / factor;
        let render = self.first.estimate.unwrap_or(period).max(self.upload.estimate.unwrap_or_default());
        let late = self.decode.estimate.unwrap_or_default().min(period / 2);
        let target = (render + late + margin).clamp(interval / 2, period + interval);
        let reserve = self
            .reserve
            .map_or(period, |prior| target.clamp(prior.saturating_sub(interval / 32), prior + interval / 8));
        self.reserve = Some(reserve);
        period - interval + reserve
    }

    // XeLL calls may replace an input. Never feed the sleep itself back into
    // the decoder. Only the part of the optical flow outside CPU processing
    // is additional work. Retain the cold phase until GPU samples arrive.
    pub fn xell(&mut self, age: D, wait: D, scanout: D, source: D, overlap: D, flow: bool) -> D {
        let work = age.saturating_sub(wait);
        if !flow {
            self.phase = None;
            return work + scanout;
        }
        let initial = source / 2;
        let target = self.flow.estimate.map_or(initial, |cost| cost.saturating_sub(overlap.min(work)).min(source));
        let prior = self.phase.unwrap_or(initial);
        let phase = target.clamp(prior.saturating_sub(source / 32), prior + source / 16);
        self.phase = Some(phase);
        work + scanout + phase
    }

    // Hysteresis is measured in submission time instead of a percentage of Hz.
    pub fn at_capacity(&mut self, interval: D, tick: D, margin: D) -> bool {
        let tolerance = if self.pressure { margin } else { margin / 2 };
        self.pressure = interval <= tick + tolerance.min(tick / 12);
        self.pressure
    }
}

// Per-format, per-workload trials. A slow direct copy can monopolize the
// render thread even when the GPU upload itself is fast.
#[derive(Default)]
pub(super) struct UploadPath {
    direct: Tail,
    staged: Tail,
    pressure: u32,
    trial: bool,
    prefer_stage: bool,
    cooldown: u32,
    preview_overruns: u32,
    preview_retry: u32,
}

impl UploadPath {
    pub fn stage_preview(&mut self, supported: bool, room: D, period: D) -> bool {
        let staged = self.staged.estimate;
        let use_stage = self.stage(supported, room, period);
        // A rejected transfer can still cost several frames in cold buffer
        // allocations on each switch. Keep a costly loss for a full trial
        // interval. Sustained direct stalls can still reopen it early.
        if !use_stage && self.staged.estimate.is_none() && staged.is_some_and(|cost| cost >= period / 2) {
            self.cooldown = 1800;
            self.preview_retry = 60;
            self.preview_overruns = 0;
        }
        use_stage
    }

    // Native originals have neither an interpolation job nor a second flip
    // using the render thread. Test a different transfer when direct writes
    // repeatedly occupy half a refresh. A trial still has to win on total P90.
    pub fn observe_preview(&mut self, direct: bool, cpu: D, gpu: D, budget: D, tick: D) {
        if self.trial == direct {
            return;
        }
        let limit = if cpu > tick / 3 { budget.min(tick) } else { budget };
        self.observe(direct, cpu, gpu, limit);
        self.preview_retry = self.preview_retry.saturating_sub(1);
        // A bandwidth change can make the previous winner miss entire
        // inputs for seconds. Re-open the comparison only on sustained
        // overruns, never on a cold buffer allocation or an isolated spike.
        let blocked = if direct { cpu } else { cpu + gpu };
        if self.cooldown == 0 || self.preview_retry != 0 || blocked < budget {
            self.preview_overruns = 0;
            return;
        }
        self.preview_overruns += 1;
        if self.preview_overruns < 3 {
            return;
        }
        self.preview_overruns = 0;
        self.preview_retry = 60;
        self.cooldown = 0;
        if self.prefer_stage {
            // The normal slack check can never pass when staging itself
            // takes longer than the capture period. Keep its measured tail.
            self.prefer_stage = false;
            self.trial = false;
            self.direct = Tail::default();
            self.pressure = 0;
        }
    }

    pub fn observe(&mut self, direct: bool, cpu: D, gpu: D, budget: D) {
        if self.trial == direct {
            return;
        } // previous path still draining
        let cost = cpu + gpu;
        if direct {
            self.direct.push(cost);
            self.pressure = (self.pressure << 1) | u32::from(cpu + gpu.min(cpu) > budget / 2);
        } else {
            self.staged.push(cost);
        }
    }

    pub fn stage(&mut self, supported: bool, room: D, period: D) -> bool {
        if !supported {
            return true;
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return self.prefer_stage;
        }
        if self.prefer_stage {
            // Re-probe only when the current frame has ample slack.
            if room <= self.staged.estimate.unwrap_or_default().max(period / 2) {
                return true;
            }
            self.prefer_stage = false;
            self.trial = false;
            self.direct = Tail::default();
            self.pressure = 0;
        }
        if !self.trial {
            if self.direct.count < 12 {
                return false;
            }
            let direct = self.direct.estimate.unwrap();
            if let Some(staged) = self.staged.estimate {
                // A known good staged path must lose by a clear margin.
                if direct + direct / 10 >= staged {
                    self.prefer_stage = true;
                    self.trial = true;
                    self.cooldown = 600;
                    return true;
                }
                self.staged = Tail::default();
                self.cooldown = 120;
                return false;
            }
            if self.pressure.count_ones() * 4 < self.direct.count as u32 || room < direct.min(period / 2) {
                return false;
            }
            self.trial = true;
        }
        if self.staged.count >= 12 {
            let staged = self.staged.estimate.unwrap();
            self.prefer_stage = staged + staged / 10 < self.direct.estimate.unwrap();
            self.trial = self.prefer_stage;
            self.cooldown = if self.prefer_stage { 600 } else { 240 };
            if !self.prefer_stage {
                self.staged = Tail::default();
            }
        }
        self.trial
    }

    pub fn selected(&self) -> bool {
        self.prefer_stage
    }
}

// Compare real source uploads, never duplicate a transfer for a probe. Hold
// paths in batches so that a cold allocation cannot win the comparison.
#[derive(Default)]
pub(super) struct P010Path {
    staged: Tail,
    direct: Tail,
    trial: bool,
    prefer_direct: Option<bool>,
    remaining: u16,
    size: usize,
}

impl P010Path {
    pub fn stage(&mut self, bytes: usize, supported: bool, slack: D, period: D) -> bool {
        if !supported {
            return true;
        }
        if self.size != bytes {
            *self = Self { size: bytes, ..Default::default() };
        }
        if let Some(direct) = self.prefer_direct {
            if self.remaining > 0 {
                self.remaining -= 1;
                return !direct;
            }
            if slack < period / 2 {
                return !direct;
            }
            // Recheck at low frequency, staying on the current path first.
            self.direct = Tail::default();
            self.staged = Tail::default();
            self.trial = direct;
            self.prefer_direct = None;
        }
        let (current, other) = if self.trial { (&self.direct, &self.staged) } else { (&self.staged, &self.direct) };
        if current.count >= 12 && other.count < 12 {
            let needed = current.estimate.unwrap_or(period / 3) * 2;
            if slack > needed && needed < period {
                self.trial = !self.trial;
            }
        }
        if self.direct.count >= 12 && self.staged.count >= 12 {
            let staged = self.staged.estimate.unwrap();
            let direct = self.direct.estimate.unwrap();
            self.trial = direct + direct / 10 < staged;
            self.prefer_direct = Some(self.trial);
            self.remaining = 900;
        }
        !self.trial
    }

    pub fn observe(&mut self, direct: bool, cost: D) {
        if direct {
            self.direct.push(cost);
        } else {
            self.staged.push(cost);
        }
    }
}

// The next original must have a separate flip opportunity. When late, retire
// only a generated picture. Account for a flip still occupying the queue.
pub(super) fn late_phase(
    now: Instant,
    next: Instant,
    tick: D,
    margin: D,
    grid: Option<RefreshGrid>,
    pending: Option<Instant>,
) -> bool {
    let open = (now + margin).max(pending.map_or(now, |last| last + tick));
    if let Some(g) = grid {
        let available = g.time(g.next(open));
        let target = g.time(g.next(next + margin));
        return available >= target && now + margin >= next;
    }
    open >= next + margin
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> D {
        D::from_millis(n)
    }

    #[test]
    fn a_costly_failed_preview_trial_is_not_repeated_while_direct_fits() {
        let mut path = UploadPath::default();
        for _ in 0..12 {
            path.observe_preview(true, ms(9), ms(1), ms(15), ms(8));
        }
        for _ in 0..12 {
            assert!(path.stage_preview(true, ms(16), ms(16)));
            path.observe_preview(false, ms(2), ms(13), ms(15), ms(8));
        }
        for _ in 0..600 {
            assert!(!path.stage_preview(true, ms(16), ms(16)));
            path.observe_preview(true, ms(9), ms(1), ms(15), ms(8));
        }
        for _ in 0..3 {
            assert!(!path.stage_preview(true, ms(16), ms(16)));
            path.observe_preview(true, ms(17), ms(1), ms(15), ms(8));
        }
        assert!(path.stage_preview(true, ms(16), ms(16)));
        assert!(path.stage_preview(false, ms(16), ms(16)));
    }

    #[test]
    fn preview_retests_sustained_stalls_but_leaves_the_normal_upload_policy_alone() {
        let mut native = UploadPath::default();
        let mut normal = UploadPath::default();
        for _ in 0..12 {
            native.observe_preview(true, ms(5), ms(1), ms(15), ms(8));
            normal.observe(true, ms(5), ms(1), ms(15));
        }
        assert!(!normal.stage(true, ms(16), ms(16)));
        assert!(native.stage(true, ms(16), ms(16)));
        for _ in 0..12 {
            native.observe_preview(false, ms(1), ms(3), ms(15), ms(8));
        }
        assert!(native.stage(true, ms(16), ms(16)) && native.selected());
        for gpu in [17, 2, 17, 17] {
            native.observe_preview(false, ms(1), ms(gpu), ms(15), ms(8));
            assert!(native.stage(true, ms(16), ms(16)));
        }
        native.observe_preview(false, ms(1), ms(17), ms(15), ms(8));
        assert!(!native.stage(true, ms(16), ms(16)));
        // A late staged sample cannot bias the new direct trial.
        native.observe_preview(false, ms(1), ms(20), ms(15), ms(8));
        for _ in 0..12 {
            native.observe_preview(true, ms(1), ms(1), ms(15), ms(8));
        }
        assert!(!native.stage(true, ms(16), ms(16)));
        assert!(native.stage(false, ms(16), ms(16)));
    }

    #[test]
    fn file_work_is_bounded_and_uses_wall_time() {
        let mut f = FileTiming::default();
        for _ in 0..100 {
            f.uploaded(ms(4));
            f.generated(ms(6));
            f.decoded(ms(1));
            f.lookahead(ms(30), 3, ms(1));
        }
        let fast = f.lookahead(ms(30), 3, ms(1));
        assert_eq!(fast, ms(28));
        for _ in 0..80 {
            f.generated(ms(80));
            assert!(f.lookahead(ms(30), 3, ms(1)) <= ms(60));
        }
        assert!(f.lookahead(ms(30), 3, ms(1)) > fast);
        assert!(f.at_capacity(ms(8), ms(8), ms(1)));
        assert!(!f.at_capacity(ms(11), ms(8), ms(1)));
    }

    #[test]
    fn p010_probes_only_with_room_and_preserves_the_faster_path() {
        let mut p = P010Path::default();
        for _ in 0..12 {
            assert!(p.stage(2000, true, ms(12), ms(16)));
            p.observe(false, ms(4));
        }
        assert!(p.stage(2000, true, ms(2), ms(16)));
        for _ in 0..12 {
            assert!(!p.stage(2000, true, ms(12), ms(16)));
            p.observe(true, ms(2));
        }
        assert!(!p.stage(2000, true, ms(2), ms(16)));
        assert!(p.stage(2000, false, ms(12), ms(16)));
        assert!(p.stage(4000, true, ms(12), ms(16)));
    }

    #[test]
    fn flow_cost_excludes_sleep_and_overlap() {
        let mut f = FileTiming::default();
        let source = ms(32);
        assert_eq!(f.xell(ms(20), ms(14), ms(8), source, ms(2), true), ms(30));
        for _ in 0..32 {
            f.flow(ms(5));
            f.xell(ms(12), ms(6), ms(8), source, ms(2), true);
        }
        assert_eq!(f.xell(ms(20), ms(14), ms(8), source, ms(2), true), ms(17));
        assert_eq!(f.xell(ms(20), ms(14), ms(8), source, ms(2), false), ms(14));
    }

    #[test]
    fn cadence_guard_requires_repeated_long_holds_and_ignores_gaps() {
        let mut q = QuarterFeedback::default();
        q.receipt(1, 1);
        q.receipt(3, 4);
        q.receipt(4, 7);
        assert_eq!(q.first_phase(ms(5), ms(8)), ms(5));
        q.receipt(5, 10);
        assert_eq!(q.first_phase(ms(5), ms(8)), ms(11));
        assert_eq!(q.first_phase(ms(20), ms(8)), ms(12));
        for id in 6..400 {
            q.receipt(id, id + 5);
        }
        assert_eq!(q.first_phase(ms(5), ms(8)), ms(5));
    }

    #[test]
    fn calibration_reacts_to_wake_overruns_and_keeps_originals() {
        let now = Instant::now();
        let mut p = DisplayCost::default();
        let first = p.margins(ms(8));
        for _ in 0..32 {
            p.wake(ms(5));
            p.preblit(ms(4));
            p.submit(ms(2));
        }
        let next = p.margins(ms(8));
        assert!(next.lead > first.lead && next.lead <= ms(8) / 3);
        let g = Some(RefreshGrid { anchor: now, period: ms(8), index: u32::MAX });
        assert!(!late_phase(now, now + ms(12), ms(8), ms(1), g, None));
        assert!(late_phase(now + ms(11), now + ms(12), ms(8), ms(1), g, None));
        assert!(late_phase(now, now + ms(5), ms(8), ms(1), None, Some(now)));
    }
}
