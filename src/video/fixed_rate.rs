//! Online source selection. The input clock advances even on repeats. There
//! is no timer, polling, lookahead or wait for the next callback here.
use super::{CaptureFrame, Change, NoiseProfile};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub(crate) struct OutputTime {
    pub pts: Duration,
    pub arrival: Instant,
}

#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct SamplingStats {
    pub picked: u64,
    pub saved: u64,
    pub early: u64,
    pub late: u64,
    pub adjustments: u64,
    pub overflow: u64,
    pub missing: u64,
    pub pts_jitter: u64,
    pub holds: u64,
    pub deferred: u64,
    pub max_defer_us: u64,
}

impl SamplingStats {
    pub fn add(&mut self, s: Self) {
        self.picked += s.picked;
        self.saved += s.saved;
        self.early += s.early;
        self.late += s.late;
        self.adjustments += s.adjustments;
        self.overflow += s.overflow;
        self.missing += s.missing;
        self.pts_jitter += s.pts_jitter;
        self.holds += s.holds;
        self.deferred += s.deferred;
        self.max_defer_us = self.max_defer_us.max(s.max_defer_us);
    }
}

#[derive(Clone)]
struct Candidate {
    frame: CaptureFrame,
    tick: u64,
}

#[derive(Clone)]
pub(crate) struct Selection {
    pub change: Change,
    // Only a candidate from an earlier callback needs to replace the input.
    pub saved: Option<CaptureFrame>,
    pub time: OutputTime,
    pub stats: SamplingStats,
}

// Inspected before Reflex, committed once only for the sample actually taken.
// Clones share pixel buffers. The candidate and incoming picture compete for
// the current output slot, with at most one carried to the following slot.
#[derive(Default, Clone)]
pub(crate) struct FixedRate {
    prior: Option<CaptureFrame>,
    pending: Option<Candidate>,
    epoch: Duration,
    tick: u64,
    goal: u64,
    last_pick: u64,
    prev_folds: u8,
    holding: bool,
    skew: i8,
    skew_samples: u8,
    cooldown: u8,
    pressure: u8,
    // Learned content spacing and absolute prediction error in capture ticks.
    spacing: f64,
    jitter: f64,
    last_change: u64,
}

impl FixedRate {
    fn restart(&mut self, frame: &CaptureFrame, stride: u64, folded: u8, change: Change, out: &mut Selection) {
        *self = Self {
            prior: Some(frame.clone()),
            epoch: frame.pts,
            goal: stride,
            prev_folds: folded,
            spacing: stride as f64,
            ..Self::default()
        };
        out.change = change;
        out.stats.picked = 1;
    }

    pub fn select(
        &mut self,
        frame: &CaptureFrame,
        stride: u32,
        folded: u8,
        noise: &mut NoiseProfile,
        can_advance: bool,
    ) -> Selection {
        let stride = u64::from(stride);
        let rate = frame.format.rate;
        let period = rate.period();
        let mut out = Selection {
            change: Change::GridSkip,
            saved: None,
            time: OutputTime { pts: frame.pts, arrival: frame.arrival },
            stats: SamplingStats::default(),
        };
        let Some(prior) = &self.prior else {
            self.restart(frame, stride, folded, Change::Unique, &mut out);
            return out;
        };
        let steps = frame.sequence.saturating_sub(prior.sequence);
        let elapsed = frame.pts.saturating_sub(prior.pts);
        let picture = noise.compare(prior, frame, prior.pts, true);
        if steps == 0 || steps > 2 * stride + 2 || elapsed > period * (2 * stride + 2) as u32 || picture == Change::Cut
        {
            // A cut wins over an older candidate, including one in the same slot.
            self.restart(frame, stride, folded, Change::Cut, &mut out);
            return out;
        }
        let mut advance = steps;
        let residual = elapsed.abs_diff(rate.time(steps));
        if residual > period / 2 {
            // A driver can number successive deliveries contiguously even
            // though one or more whole sample times are missing.
            let measured = (elapsed.as_secs_f64() * rate.fps()).round() as u64;
            if measured > steps && elapsed.abs_diff(rate.time(measured)) < period / 4 {
                advance = measured;
            }
        }
        out.stats.missing = advance.saturating_sub(1 + self.prev_folds as u64);
        out.stats.pts_jitter = u64::from(advance == steps && residual > period / 64);
        self.prior = Some(frame.clone());
        self.prev_folds = folded;
        self.tick += advance;
        let now = self.tick + u64::from(folded);
        let new = picture == Change::Unique;
        if self.holding && new {
            self.restart(frame, stride, folded, Change::Resume, &mut out);
            return out;
        }
        if new {
            let gap = (self.tick - self.last_change) as f64;
            self.last_change = self.tick;
            let error = gap - self.spacing;
            self.spacing += error * 0.25;
            self.jitter += (error.abs() - self.jitter) * 0.25;
        }

        // The clock never blocks a worker. With no new pixels, leave the
        // displayed texture in place. Only enter static refresh after the
        // learned motion envelope has passed, or when already holding.
        if !new && self.pending.is_none() {
            if picture == Change::DisplayMapping {
                out.change = Change::DisplayMapping;
                return out;
            }
            let quiet = (self.spacing + self.jitter).clamp(stride as f64, (stride * 2) as f64);
            if now >= self.goal && (self.holding || (now - self.last_pick) as f64 > quiet + stride as f64) {
                self.holding = true;
                self.last_pick = now;
                self.goal = now + stride;
                out.change = Change::Still;
                out.stats.holds = 1;
            }
            return out;
        }

        // Bursty content may use otherwise idle display capacity. Adapt the
        // advance to observed variation, bounded by a single output position.
        // If the source persistently outruns the budget, stop borrowing.
        let ahead = if self.spacing + self.jitter >= stride as f64 {
            (1 + (2.0 * self.jitter).round() as u64).min(stride)
        } else {
            1
        };
        let early = now + ahead >= self.goal && can_advance && self.pressure == 0;
        if now < self.goal && !early {
            if new {
                if self.pending.is_some() {
                    out.stats.overflow += 1;
                    self.pressure = stride as u8;
                }
                self.pending = Some(Candidate { frame: frame.clone(), tick: self.tick });
            } else if picture == Change::DisplayMapping
                && let Some(pending) = &mut self.pending
            {
                pending.frame.pixels = frame.pixels.clone();
            }
            return out;
        }

        out.change = Change::Unique;
        let mut source_tick = self.tick;
        if let Some(mut pending) = self.pending.take() {
            // A display permit may arrive before the nominal target. Give
            // that opportunity to the older short picture as well, keeping
            // its successor's pixels and original PTS for the next position.
            let in_window = self.tick <= self.goal + 1;
            if !new || (self.pressure == 0 && in_window) {
                if new {
                    self.pending = Some(Candidate { frame: frame.clone(), tick: self.tick });
                    out.stats.saved = 1;
                } else if picture == Change::DisplayMapping {
                    pending.frame.pixels = frame.pixels.clone();
                }
                source_tick = pending.tick;
                out.stats.deferred = 1;
                out.stats.max_defer_us =
                    frame.arrival.saturating_duration_since(pending.frame.arrival).as_micros() as u64;
                out.saved = Some(pending.frame);
            } else {
                out.stats.overflow += 1;
                self.pressure = stride as u8 + 1;
            }
        }
        self.pressure = self.pressure.saturating_sub(1);
        out.stats.picked = 1;
        out.stats.early = u64::from(now < self.goal);
        out.stats.late = u64::from(now > self.goal);

        // Preserve the selected sample's own timestamps for latency, HDR and
        // audio. Derive the presentation clock directly from a rational epoch.
        // A gap beyond the correction window skips stale output positions.
        if self.tick > self.goal + 1 {
            self.goal = self.tick;
            self.skew_samples = 0;
        }
        out.time.pts = self.epoch + rate.time(self.goal);
        // Never backdate GPU deadlines to a target that elapsed before the
        // chosen source became available. Only the media clock is regularized.
        // Two short pictures can put every subsequent candidate a whole
        // stride ahead of its goal. Compare the chosen picture, not the
        // callback that released it. Require a stable offset before slewing
        // one tick at a time so successive clock positions stay distinct.
        let offset = i128::from(source_tick) - i128::from(self.goal);
        let offset = if (-i128::from(stride)..=1).contains(&offset) { offset as i8 } else { 0 };
        self.last_pick = now;
        self.goal += stride;
        if self.cooldown > 0 || self.pressure > 0 || offset == 0 {
            self.cooldown = self.cooldown.saturating_sub(1);
            self.skew_samples = 0;
        } else {
            self.skew_samples = if self.skew == offset { self.skew_samples + 1 } else { 1 };
            self.skew = offset;
            if self.skew_samples >= 3 {
                self.goal = self.goal.saturating_add_signed(i64::from(offset.signum()));
                self.cooldown = stride as u8;
                self.skew_samples = 0;
                out.stats.adjustments = 1;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
