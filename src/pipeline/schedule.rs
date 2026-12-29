//! Convert a new original and its predecessor into ordered presentation slots.
//! Capture follows the display clock. File playback uses decoder release times.
use super::*;

// Capture period and output interval may differ even at 2x. Both are
// needed when preserving pending originals across a new capture callback.
#[derive(Clone, Copy)]
struct PairTiming {
    now: Instant,
    capture: Duration,
    nominal_period: Duration,
    interval: Duration,
    actual: u32,
    sync_interval: u32,
    sync: DisplaySync,
    refresh: f64,
}

// The capture clock selects a cadence before GPU cost and queue pressure
// determine which output deadlines can still be met.
struct PairCadence {
    timing: PairTiming,
    requested: u32,
    anchor: Instant,
    capture_ticks: u32,
    pair_ticks: Option<u32>,
    grid: Option<RefreshGrid>,
    plan: Option<fractional::Plan>,
    regular: bool,
    fixed_capture: bool,
    balanced_pair: bool,
    live_burst: bool,
    eight_pair: bool,
    four_triple: bool,
    quad_at_refresh: bool,
    transport_pair: bool,
    variable_transport: bool,
    missed_input: bool,
}

struct OutputPlan {
    deadlines: Option<[Instant; 4]>,
    burst_origin: Option<Instant>,
    grid_pair: Option<RefreshGrid>,
    burst_grid: Option<RefreshGrid>,
    pace_burst: bool,
    burst_eight: bool,
    triple_four: bool,
    variable: bool,
    adaptive_pair: bool,
}

impl Engine {
    pub(super) fn vfg_double(&self) -> bool {
        self.settings.selected_multiplier() == 2 && matches!(self.pair, Some(PairGenerator::Vfg(_)))
    }

    pub(super) fn driver_clock(&self) -> bool {
        self.driver_refresh.variable
            && self.present_mode() == DisplaySync::Vsync
            && self.metrics.value.simulated_display_hz.is_none()
            && !self.metrics.value.display_lock.requested
    }

    // Driver activity can invalidate a fixed refresh grid. It must never
    // change the user's Present flags. Keep the source clock for these
    // regular half-rate groups even when the driver stops reporting flips.
    fn driver_pair_clock(&self, capture_ticks: u32) -> bool {
        self.driver_clock() && (capture_ticks == 4 || (capture_ticks == 2 && self.settings.selected_multiplier() == 3))
    }

    pub(super) fn variable_vfg(&self, period: Duration, refresh: f64) -> bool {
        self.live_source
            && self.settings.generation_enabled
            && matches!(self.pair, Some(PairGenerator::Vfg(_)))
            && (self.present_mode() == DisplaySync::Vrr
                || self.driver_pair_clock(vfg_sync_interval(period / 2, refresh)))
    }

    pub(super) fn schedule(&mut self, pair: FramePair) {
        let cadence = self.measure_cadence(&pair);
        if let Some(cut) = pair.cut_due {
            self.schedule_cut(pair.real, cut, cadence.timing, cadence.capture_ticks, cadence.plan);
        } else if let Some(release) = pair.file_release
            && self.pair.is_some()
            && cadence.timing.actual > 1
        {
            self.schedule_file(pair.previous, pair.real, release, cadence.timing);
        } else {
            let outputs = self.plan_outputs(&pair, &cadence);
            self.queue_outputs(pair, cadence, outputs);
        }
    }

    fn measure_cadence(&mut self, pair: &FramePair) -> PairCadence {
        let previous = &pair.previous;
        let real = &pair.real;
        let selected = self.settings.selected_multiplier();
        // A short DXGI sample can underestimate the mode rate under load.
        let refresh = self.metrics.value.simulated_display_hz.unwrap_or(self.refresh);
        let capture = pair.format.rate.period();
        let matched = (capture.as_secs_f64() * refresh - 1.0).abs() <= 0.02;
        let mode = self.dedup_mode(pair.format);
        let dedup = mode != DedupMode::Off;
        let third = mode == DedupMode::ThirdRate;
        let source_period = mode.stride().map(|n| pair.format.rate.time(n.into()));
        let live_double = self.live_source && self.pair.is_some() && selected == 2;
        let capture_ticks = vfg_sync_interval(capture, refresh);
        let sync = self.present_mode();
        let manual_vrr =
            sync == DisplaySync::Vrr && self.live_source && matches!(self.pair, Some(PairGenerator::Vfg(_)));
        self.pace_vrr = manual_vrr || (sync == DisplaySync::Vrr && live_double);
        let variable_clock = self.live_source
            && self.pair.is_some()
            && mode == DedupMode::HalfRate
            && self.driver_pair_clock(capture_ticks);
        let fixed_pairs = self.fixed_pairs();
        let eight_pair = fixed_pairs && !third && capture_ticks == 4;
        // A missed receipt must not toggle the motion fractions, CUDA graphs
        // and swap-chain queue depth in the middle of a stable stream.
        if !fixed_pairs || capture_ticks != 2 || !self.allow_four_refresh {
            self.four_confirmed = false;
        } else if self.metrics.fixed_grid(Instant::now()).is_some() {
            self.four_confirmed = true;
        }
        let half_rate_triple = mode == DedupMode::HalfRate && selected == 3 && capture_ticks == 2;
        let four_triple = self.live_source && half_rate_triple && (variable_clock || self.four_confirmed);
        // One output per refresh needs ordered permits, even before the first
        // DXGI samples arrive. The monitor mode gives us the ratio here.
        let quad_at_refresh = fixed_pairs && mode == DedupMode::HalfRate && selected == 4 && capture_ticks == 2;
        let grid =
            self.metrics.fixed_grid(Instant::now()).filter(|_| self.live_source && fixed_pairs && !half_rate_triple);
        let transport = eight_pair
            || (variable_clock && capture_ticks == 4)
            || manual_vrr
            || four_triple
            || quad_at_refresh
            || (fixed_pairs && capture_ticks == 2 && self.vfg_double())
            || (grid.is_some() && mode == DedupMode::HalfRate);
        let half_rate = self.live_source
            && mode == DedupMode::HalfRate
            && ((fixed_pairs && live_double && capture_ticks == 2) || transport);
        let transport_gap = previous
            .as_ref()
            .filter(|prior| half_rate && transport && real.sequence.checked_sub(prior.sequence) == Some(2))
            .and_then(|prior| real.pts.checked_sub(prior.pts));
        let missed_input = transport_gap.is_some_and(|gap| gap.abs_diff(capture * 3) <= capture / 4);
        let transport_pair = missed_input || transport_gap.is_some_and(|gap| gap.abs_diff(capture * 2) <= capture / 2);
        if missed_input && let Some(trace) = &self.metrics.trace {
            trace.record("capture_clock_gap", qpc_now(), real.sequence, None, 1);
        }
        let cadence = if third {
            pair.format.rate.time(3)
        } else if transport_pair {
            capture * 2
        } else if half_rate {
            half_rate_period(self.cadence.period(capture * 2), capture)
        } else {
            self.cadence.period(capture)
        };
        let fixed_capture = self.paced_pairs() && matched && !self.pace_vrr;
        let balanced_pair = fixed_capture && selected == 2;
        let anchor = if fixed_capture {
            let anchor = self.pair_clock.anchor(real.clock.pts, real.clock.arrival, capture);
            let now = Instant::now();
            let queued = self.metrics.fixed_grid(now).and_then(|_| self.metrics.scanout_delay(now));
            self.pair_clock.display_credit(queued, capture);
            anchor
        } else {
            real.clock.arrival
        };
        let pair_ticks = previous.as_ref().filter(|_| fixed_capture).and_then(|prior| {
            if third {
                return Some(3);
            }
            let gap = real.clock.pts.saturating_sub(prior.clock.pts);
            if gap.abs_diff(capture * 3) <= capture / 4 && self.cadence.smooth_span(capture, selected) == Some(3) {
                Some(3)
            } else {
                vsync_pair_ticks(gap, capture, refresh)
            }
        });
        let nominal_period = if !self.live_source {
            self.cadence.file_period(capture)
        } else if let Some(period) = source_period {
            if half_rate && cadence > period + capture / 2 { cadence } else { period }
        } else {
            pair_ticks.map_or_else(|| self.cadence.period(capture * if dedup { 2 } else { 1 }), |ticks| capture * ticks)
        };
        let requested = if self.settings.generation_enabled { selected } else { 1 };
        let vrr = sync == DisplaySync::Vrr;
        let four_triple = four_triple && requested == 3 && vfg_sync_interval(nominal_period / 2, refresh) == 2;
        let regular = transport_pair
            || previous.as_ref().is_some_and(|prior| {
                real.clock.pts.saturating_sub(prior.clock.pts).abs_diff(nominal_period)
                    <= nominal_period / requested.max(1) / 4
            });
        let quad_at_refresh =
            quad_at_refresh && regular && requested == 4 && vfg_sync_interval(nominal_period / 2, refresh) == 2;
        let plan = self.pair_clock.fractional.next(
            nominal_period,
            requested,
            grid.filter(|_| {
                (regular || pair.cut_due.is_some())
                    && !quad_at_refresh
                    && !(third && matched && requested == 2)
                    && !(eight_pair && vfg_sync_interval(nominal_period / 2, refresh) == 4)
            }),
        );
        let variable_transport = (manual_vrr && regular) || (variable_clock && transport_pair);
        let live_burst = variable_transport
            || (self.live_source
                && self.pair.is_some()
                && !vrr
                && (plan.is_some()
                    || four_triple
                    || quad_at_refresh
                    || (third && matched && requested == 3)
                    || fits_live_burst(requested, nominal_period, refresh)));
        let actual = self.effective_multiplier(requested, nominal_period, refresh, previous.is_some(), vrr, live_burst);
        // A 59.94 Hz input on a 120 Hz display also has two output slots.
        // Use the content clock for these pairs, including VRR, independently
        // of duplicate detection. Never use a one-refresh deadline for both
        // upload and inference. Carry the previous original across callbacks.
        let expanded = live_double
            && actual == 2
            && !fixed_capture
            && self.paced_pairs()
            && (transport_pair
                || previous.as_ref().is_some_and(|prior| {
                    real.clock.pts.saturating_sub(prior.clock.pts).abs_diff(nominal_period) <= nominal_period / 4
                }));
        let capture = if expanded { nominal_period / 2 } else { capture };
        let pair_ticks = if expanded { Some(2) } else { pair_ticks };
        let balanced_pair = balanced_pair || expanded;
        let anchor = if expanded {
            let anchor = if transport_pair {
                self.pair_clock.transport_anchor(real.clock.pts, real.clock.arrival, nominal_period)
            } else {
                self.pair_clock.anchor(real.clock.pts, real.clock.arrival, capture)
            };
            let measured = (!self.pace_vrr).then(|| self.metrics.scanout_delay(Instant::now())).flatten();
            self.pair_clock.display_credit(measured, capture);
            anchor
        } else {
            anchor
        };
        if requested > 1 && previous.is_some() {
            self.metrics.value.interpolation_pairs += 1;
        }
        if matches!(self.pair, Some(PairGenerator::Vfg(_))) && previous.is_some() {
            self.metrics.value.vfg_opportunities += u64::from(actual.saturating_sub(1));
        }
        let now = Instant::now();
        self.metrics.value.requested_multiplier = requested;
        self.metrics.value.effective_multiplier = actual;
        self.metrics.value.target_fps = f64::from(requested) / nominal_period.as_secs_f64();
        if pair.file_release.is_some()
            && let Some(trace) = &self.metrics.trace
        {
            trace.record(
                "file_multiplier",
                qpc_now(),
                real.sequence,
                Some(nominal_period.as_micros() as u64),
                u64::from(actual),
            );
        }

        let interval = nominal_period / actual;
        let sync_interval = if fixed_pairs { vfg_sync_interval(interval, refresh) } else { 1 };
        let timing = PairTiming { now, capture, nominal_period, interval, actual, sync_interval, sync, refresh };
        PairCadence {
            timing,
            requested,
            anchor,
            capture_ticks,
            pair_ticks,
            grid,
            plan,
            regular,
            fixed_capture,
            balanced_pair,
            live_burst,
            eight_pair,
            four_triple: four_triple && fixed_pairs,
            quad_at_refresh,
            transport_pair,
            variable_transport,
            missed_input,
        }
    }

    // Some limits are advisory. Only an unavailable provider or missing
    // XeSS motion support forces the output multiplier back to one.
    fn effective_multiplier(
        &mut self,
        requested: u32,
        nominal_period: Duration,
        refresh: f64,
        has_previous: bool,
        vrr: bool,
        live_burst: bool,
    ) -> u32 {
        let file_pairs = !self.live_source && self.pair.is_some();
        self.select_vfg_indexing(requested);
        let limits = &mut self.metrics.value.fallbacks;
        let actual = if let Some(generator) = &self.pair {
            if file_pairs
                && let PairGenerator::Vfg(vfg) = generator
                && !vfg.indexed()
                && vfg.native_file_over_budget(requested, nominal_period)
            {
                limits.hit(Reason::FileCost);
            }
            requested
        } else if let Some(provider) = self.xess.as_ref().filter(|_| self.xess_active) {
            if !provider.motion_available() {
                limits.hit(Reason::XessMotion);
                1
            } else {
                requested
            }
        } else {
            1
        };
        if actual > 1 && has_previous {
            let fixed = !vrr && self.pair.is_some();
            if display_limited(requested, nominal_period, refresh, fixed) {
                limits.hit(Reason::Refresh);
            } else if fixed
                && !live_burst
                && !(file_pairs && self.index_wanted)
                && uneven_cadence(requested, nominal_period, refresh)
            {
                limits.hit(Reason::Uneven);
            }
        }
        actual
    }

    fn plan_outputs(&mut self, pair: &FramePair, cadence: &PairCadence) -> OutputPlan {
        let real = &pair.real;
        let queue_delay = pair.queue_delay;
        let PairCadence {
            timing,
            anchor,
            pair_ticks,
            grid,
            plan,
            regular,
            fixed_capture,
            balanced_pair,
            live_burst,
            eight_pair,
            four_triple,
            quad_at_refresh,
            transport_pair,
            variable_transport,
            missed_input,
            ..
        } = *cadence;
        let PairTiming { now, nominal_period, actual, interval, capture, sync, refresh, sync_interval } = timing;

        // A two-tick source can sustain 2x even when upload plus VFG takes
        // longer than one display tick. Pace from its measured readiness.
        let regular_burst = actual >= 3 && regular;
        let indexed = self.pair.as_ref().is_some_and(PairGenerator::indexed);
        let pace_burst = regular_burst && self.paced_pairs() && (live_burst || indexed);
        let burst_eight = eight_pair && pace_burst && live_burst && vfg_sync_interval(nominal_period / 2, refresh) == 4;
        let triple_four = four_triple && pace_burst && actual == 3;
        let variable = variable_transport && ((balanced_pair && actual == 2) || (pace_burst && live_burst));
        // Keep the short original deadline for the first model invocation.
        // Even an expired job contributes a lower bound on readiness.
        let pair_phase = if eight_pair && sync_interval == 4 && !self.driver_refresh.variable {
            self.metrics.four_refresh_grid(now)
        } else {
            self.metrics.fixed_grid(now)
        };
        // Keep a measured 2/2 phase across a short interruption in DXGI
        // receipts. Switching clocks for one pair can create a 3/1 cadence.
        let double_four = transport_pair && sync_interval == 2 && self.vfg_double();
        let pair_phase = if (double_four || matches!(self.pair, Some(PairGenerator::Memc(_))))
            && sync_interval == 2
            && balanced_pair
            && regular
            && !self.pace_vrr
            && !self.driver_refresh.variable
            && !self.metrics.value.driver_vrr.is_some_and(|driver| driver.active)
        {
            self.pair_clock.recent_pair_grid(now, pair_phase)
        } else {
            self.pair_clock.last_pair_grid = None;
            pair_phase
        };
        let grid_pair = pair_phase.filter(|grid| {
            !variable
                && balanced_pair
                && actual == 2
                && pair_ticks == Some(2)
                && !self.pair_clock.ready.is_empty()
                && regular
                && !self.pace_vrr
                && !self.metrics.value.display_lock.requested
                && pair_grid(nominal_period, *grid)
        });
        if self.live_source && sync != DisplaySync::Vrr && !variable && self.pair_clock.ready.len() >= 8 {
            let using_source = if triple_four || quad_at_refresh || plan.is_some() {
                false
            } else if pace_burst && live_burst {
                self.metrics.fixed_grid(now).is_none_or(|grid| {
                    let span = nominal_period.as_secs_f64() / grid.period.as_secs_f64();
                    span.round() < f64::from(2 * actual) || (span - span.round()).abs() > 0.04
                })
            } else {
                balanced_pair
                    && actual == 2
                    && pair_ticks == Some(2)
                    && grid_pair.is_none()
                    && !self.metrics.value.display_lock.requested
                    && interval.as_secs_f64() * refresh >= 1.98
            };
            if using_source {
                self.metrics.value.fallbacks.note(Reason::SourceClock);
            }
        }
        let margins = self.margins();
        let occupied = self.slots.back().map_or(Duration::ZERO, |s| s.due.saturating_duration_since(now));
        let mut burst_origin = None;
        let adaptive_pair = (double_four || (eight_pair && sync_interval == 4)) && grid_pair.is_some();
        let burst_grid = if burst_eight { self.metrics.fixed_grid(now) } else { None };
        let deadlines = if let Some((p, grid)) = plan.zip(grid) {
            let base = if actual == 2 && (balanced_pair || fixed_capture) {
                anchor
            } else if transport_pair {
                self.pair_clock.transport_anchor(real.clock.pts, real.clock.arrival, nominal_period)
            } else {
                self.pair_clock.anchor(real.clock.pts, real.clock.arrival, nominal_period / 2)
            };
            let lead = self.pair_clock.burst.lead(nominal_period, actual, p.tick, occupied, margins.lead);
            burst_origin = Some(base);
            if let Some(trace) = &self.metrics.trace {
                trace.record("fractional_grid_ns", qpc_now(), real.sequence, None, p.tick.as_nanos() as u64);
            }
            Some(p.deadlines(grid, base + lead, self.real_due))
        } else if quad_at_refresh {
            Some(self.pair_clock.quad_deadlines(real.clock, nominal_period))
        } else if triple_four {
            let base = self.pair_clock.transport_anchor(real.clock.pts, real.clock.arrival, nominal_period);
            let step = nominal_period / 4;
            // Include the last phase's readiness relative to its own slot.
            // A single waitable permit serializes the flips. Reclaim only
            // measured queue time beyond one refresh, never the GPU work.
            let credit = self.metrics.scanout_delay(now).unwrap_or_default().saturating_sub(step).min(step / 3);
            let budget = self.pair_clock.burst.lead(nominal_period, actual, step, occupied, margins.lead);
            let lead = self.quarter_feedback.first_phase(budget.saturating_sub(credit + step / 3), step);
            burst_origin = Some(base);
            if let Some(trace) = &self.metrics.trace {
                trace.record("four_refresh_lead_us", qpc_now(), real.sequence, None, lead.as_micros() as u64);
            }
            Some(quarter_deadlines(base + lead, nominal_period, self.real_due, self.metrics.fixed_grid(now)))
        } else if burst_eight || adaptive_pair || variable {
            let base = if actual == 2 {
                anchor
            } else if transport_pair {
                self.pair_clock.transport_anchor(real.clock.pts, real.clock.arrival, nominal_period)
            } else {
                self.pair_clock.anchor(real.clock.pts, real.clock.arrival, nominal_period / 2)
            };
            let tick = if double_four { nominal_period / 4 } else { nominal_period / 8 };
            let budget = self.pair_clock.burst.lead(nominal_period, actual, tick, occupied, margins.lead);
            // For 2/2 the display grid already adds half a refresh to
            // readiness before rounding. Count that margin only once.
            let lead = if double_four { budget.saturating_sub(tick / 2) } else { budget };
            if let Some(trace) = &self.metrics.trace {
                trace.record("burst_lead_us", qpc_now(), real.sequence, None, lead.as_micros() as u64);
            }
            // Do not budget the wait for a previous pre-blit twice.
            burst_origin = Some(base + queue_delay.min(tick / 4));
            if variable {
                Some(pacing::variable_burst(base + lead, nominal_period, actual, self.real_due, missed_input))
            } else {
                Some(self.pair_clock.pacer.schedule(
                    base + lead,
                    nominal_period,
                    actual,
                    self.real_due,
                    grid_pair.or(burst_grid),
                    missed_input,
                ))
            }
        } else if let Some(grid) = grid_pair {
            let phase = self.pair_clock.grid_phase(interval, grid.period, margins, occupied);
            // On a two-refresh grid, a cross-adapter blit of the midpoint
            // needs the same lead as an already prepared original. Give
            // both flips one refresh of headroom before rounding as a pair.
            let phase = if sync_interval == 2 && matches!(self.pair, Some(PairGenerator::Memc(_))) {
                phase.max(interval + grid.period)
            } else {
                phase
            };
            let advance = if sync_interval == 1 {
                (interval * 2).saturating_sub(phase).min(grid.period / 4)
            } else if self.dedup_mode(pair.format).stride().is_some() {
                self.pair_clock.sampled_grid_credit(grid.period, margins.lead)
            } else {
                Duration::ZERO
            };
            let first = anchor + phase - grid.period / 4 - advance;
            Some(burst_deadlines(first, nominal_period, actual, self.real_due, Some(grid)))
        } else if pace_burst && live_burst {
            let base = self.pair_clock.anchor(real.clock.pts, real.clock.arrival, nominal_period / 2);
            // With batched inference the remaining CUDA work can overlap
            // the first output copy and blit. Reserve room for that blit.
            let blit = if indexed { margins.lead } else { Duration::ZERO };
            let lead = (self.pair_clock.phase(interval, interval * 2, margins, occupied) + blit).min(interval * 3 / 2);
            Some(burst_deadlines(base + lead, nominal_period, actual, self.real_due, self.metrics.fixed_grid(now)))
        } else {
            None
        };
        self.real_due = if let Some(times) = deadlines {
            Some(times[actual as usize - 1])
        } else if pace_burst {
            // At the display ceiling the first phase computes shared features.
            // Later phases only run the heads.
            let cost = self
                .pair
                .as_ref()
                .and_then(PairGenerator::as_vfg)
                .and_then(Vfg::first_phase_time)
                .unwrap_or(if self.settings.quality == 2 { interval * 2 } else { interval });
            let lead = cost.saturating_sub(interval / 4).clamp(interval / 2, interval * 5 / 2);
            Some(anchor + interval * (actual - 1) + lead)
        } else {
            let initial = capture * 5 / 8;
            let phase = if balanced_pair {
                self.pair_clock.phase(capture, capture * 2, margins, occupied)
            } else if fixed_capture {
                self.pair_clock.phase(capture, capture, margins, occupied).min(initial)
            } else {
                initial
            };
            balanced_vsync_due(self.real_due, anchor, capture, phase, pair_ticks, actual)
        };
        OutputPlan {
            deadlines,
            burst_origin,
            grid_pair,
            burst_grid,
            pace_burst,
            burst_eight,
            triple_four,
            variable,
            adaptive_pair,
        }
    }

    fn queue_outputs(&mut self, pair: FramePair, cadence: PairCadence, outputs: OutputPlan) {
        let FramePair { previous, real, xess_id, nr_active, .. } = pair;
        let PairCadence { timing, requested, pair_ticks, balanced_pair, plan, regular, .. } = cadence;
        let PairTiming { now, nominal_period, actual, interval, capture, sync, refresh, sync_interval } = timing;
        let OutputPlan {
            deadlines,
            burst_origin,
            grid_pair,
            burst_grid,
            pace_burst,
            burst_eight,
            triple_four,
            variable,
            adaptive_pair,
        } = outputs;
        let triple_eight = burst_eight && actual == 3;

        // An early capture callback can overtake the display permit for the
        // previous original, even in a steady two-tick cadence. Preserve its
        // slot for one late refresh within the source pair's lookahead.
        let sampled = self.dedup_mode(pair.format).stride().is_some() && self.pair.is_some();
        // Only shorten a pair when the sampler advances its output clock.
        // A saved picture can be a capture tick old before it is selected.
        // Its capture time still measures latency, but backdating the GPU
        // deadline to it can expire every midpoint before the first submit.
        let burst = previous.as_ref().and_then(|prior| {
            let gap = real.clock.pts.saturating_sub(prior.clock.pts);
            let tick = pair.format.rate.period();
            if sampled
                && actual == 2
                && self.paced_pairs()
                && plan.is_none()
                && !variable
                && gap + tick / 2 < nominal_period
            {
                let flip = Duration::from_secs_f64(1. / refresh.max(1.));
                let spacing = (gap / 2).min(interval).max(flip);
                Some((real.clock.arrival + self.margins().lead, spacing, flip))
            } else {
                None
            }
        });
        let carry_age = match pair_ticks {
            // A slow upload can cross the permit for the prior original.
            // Retain that one original for at most one more refresh.
            _ if cadence.quad_at_refresh => Some(nominal_period + interval * 2),
            _ if pace_burst || sampled => Some(nominal_period + interval),
            Some(1) => Some(capture * 2),
            Some(2 | 3) if requested == 2 && (actual == 2 || balanced_pair) => Some(capture * 3),
            _ => None,
        };
        let extend_burst = burst_eight || triple_four || variable || plan.is_some();
        let mut pending_original =
            self.take_pending_original(previous.as_ref(), timing, carry_age, balanced_pair, extend_burst);
        let preceding_slot = pending_original
            .as_ref()
            .and_then(|original| self.take_preceding_slot(original, timing, pace_burst, requested, balanced_pair));
        if self.metrics.value.display_lock.requested
            && self.live_source
            && actual == 2
            && self.pair.is_some()
            && sync == DisplaySync::Vsync
            && pending_original.is_none()
        {
            self.schedule_deadline_pair(now, nominal_period, previous, real);
        } else {
            let now = Instant::now();
            self.replace_slots();
            let period = if pair_ticks == Some(3) && actual == 2 { capture } else { interval };
            let generate = self.pair.is_some() && previous.is_some() && actual > 1;
            let due = |index| {
                let planned = match (deadlines, self.real_due) {
                    (Some(times), _) => times[index as usize],
                    (None, Some(end)) => end - period * (actual - 1 - index),
                    (None, None) => balanced_due(real.clock.arrival, now, period, index, sync),
                };
                burst.map_or(planned, |(start, spacing, _)| planned.min(start + spacing * index)).max(now)
            };
            if generate && let Some(previous) = previous {
                // Keep the phases of an eight-refresh or source-clock group
                // intact. On shorter grids, a late original may need the
                // refresh that would otherwise hold the first interpolation.
                let mut first = 1;
                if sampled
                    && !burst_eight
                    && !variable
                    && !adaptive_pair
                    && let Some(old) = pending_original.as_mut()
                {
                    let flip = Duration::from_secs_f64(1. / refresh.max(1.));
                    let end = due(actual - 1);
                    let available = end.saturating_duration_since(old.due.max(now));
                    if available < flip * (old.sync_interval + actual - 1) {
                        old.sync_interval = 1;
                    }
                    // At one picture per refresh the preceding permit can
                    // already be available when upload returns. Only a full
                    // tick of lateness costs a phase on this ordered path.
                    let slack = if cadence.quad_at_refresh { flip } else { flip / 4 };
                    if available + slack < flip * actual && plan.is_none() && !triple_four {
                        old.due = old.due.min(now);
                        let room = (end.saturating_duration_since(now) + slack).as_nanos() / flip.as_nanos();
                        first = actual - (room as u32).clamp(1, actual) + 1;
                        if first > 1 {
                            self.metrics.value.skipped += u64::from(first - 1);
                            if let Some(trace) = &self.metrics.trace {
                                trace.record(
                                    "sampling_priority",
                                    qpc_now(),
                                    real.sequence,
                                    Some(previous.sequence),
                                    u64::from(first - 1),
                                );
                            }
                        }
                    }
                }
                for index in first..actual {
                    let fraction = if let Some(plan) = plan {
                        plan.fraction(index)
                    } else if triple_four {
                        if index == 1 { 0.5 } else { 0.75 }
                    } else if triple_eight {
                        THREE_ON_EIGHT[index as usize - 1] as f32 / 8.0
                    } else {
                        balanced_fraction(index, actual, pair_ticks)
                    };
                    self.slots.push_back(Slot::interpolate(
                        due(index - 1),
                        previous.clone(),
                        real.clone(),
                        fraction,
                        actual,
                    ));
                }
            }
            let mut original = Slot::real(if generate { due(actual - 1) } else { now }, real);
            if !self.settings.generation_enabled && self.live_source {
                original.prepared = pair.prepared;
                self.schedule_preview(&mut original, now);
            }
            original.xess_id = xess_id;
            if xess_id.is_some() {
                original.multiplier = actual;
                if actual > 1
                    && self.settings.flow.enabled
                    && !original.reference.discontinuity
                    && self.last_xess.is_some()
                    && original.reference.vector_reference.is_none()
                    && !self.settings.source_flow(nr_active)
                {
                    original.flow_deadline =
                        Some(xess_flow_deadline(original.reference.clock.arrival, nominal_period, self.margins().lead));
                }
            }
            self.slots.push_back(original);
        }
        let original_pair = self.pair.is_some();
        for (phase, slot) in self.slots.iter_mut().enumerate() {
            slot.refresh_paced = balanced_pair && pair_ticks == Some(2) && actual == 2 && slot.locked.is_none();
            if let Some(p) = plan {
                slot.source_paced = true;
                slot.refresh_paced = false;
                slot.exact_timestep = !p.uniform();
                slot.fractional_tick = Some(p.tick);
                slot.sync_interval = p.hold(phase);
                if slot.previous.is_some() {
                    slot.burst_origin = burst_origin.map(|t| t + p.offset(phase));
                }
                continue;
            }
            // At 40×2 on fixed 120 Hz, hold each original for two
            // refreshes and the generated 2/3 position for one.
            if pair_ticks == Some(3)
                && actual == 2
                && self.settings.dedup == DedupMode::ThirdRate
                && sync == DisplaySync::Vsync
                && original_pair
            {
                slot.sync_interval = if slot.previous.is_some() { 1 } else { 2 };
                slot.exact_timestep = true;
            }
            slot.source_paced = variable || triple_four;
            slot.feedback_paced = adaptive_pair || burst_eight;
            slot.grid_interval =
                grid_pair.map(|grid| if adaptive_pair { grid.period * sync_interval } else { interval });
            if slot.previous.is_some() {
                // G2 trails G1 by two refreshes at both 3x and 4x. Any
                // slower later phase can determine the budget of the pair.
                let spacing = if variable { interval } else { nominal_period / 4 };
                slot.burst_origin = burst_origin.map(|base| base + spacing * phase as u32);
            }
            if regular && (slot.refresh_paced || pace_burst) {
                // Present specifies how long THIS frame stays. Between originals
                // the gaps are 3/2/3, so the first interpolation holds for two.
                slot.sync_interval = if triple_eight {
                    triple_interval(phase)
                }
                // DXGI holds the original for two refreshes. The two
                // intermediate pictures each get a single refresh.
                else if triple_four {
                    if phase == 2 { 2 } else { 1 }
                } else {
                    sync_interval
                };
            }
            if slot.previous.is_some()
                && let Some((_, spacing, flip)) = burst
            {
                let room = (spacing.as_nanos() / flip.as_nanos()).max(1) as u32;
                slot.sync_interval = slot.sync_interval.min(room);
            }
            // Once scheduled on a grid, keep its release lead for every slot.
            // A delayed DXGI sample during the burst must not move a prepared
            // picture's release by 3/8 of a refresh while waiting for a fence.
            if let Some(grid) = burst_grid {
                slot.grid_interval = Some(grid.period * slot.sync_interval);
            }
        }
        if let Some(original) = pending_original {
            self.slots.push_front(original);
        }
        if let Some(slot) = preceding_slot {
            self.slots.push_front(slot);
        }
    }

    fn schedule_cut(
        &mut self,
        real: Rc<RealFrame>,
        (end, before): (Instant, Rc<RealFrame>),
        timing: PairTiming,
        capture_ticks: u32,
        plan: Option<fractional::Plan>,
    ) {
        let PairTiming { actual, interval, sync_interval, .. } = timing;
        // Keep the old scene visible up to the cut. The next scene's
        // first original must not leap ahead of an already scheduled flip.
        let mut original = Slot::real(end, real);
        if let Some(plan) = plan {
            original.source_paced = true;
            original.sync_interval = plan.hold(actual as usize - 1);
            original.fractional_tick = Some(plan.tick);
        } else if self.variable_vfg(timing.nominal_period, timing.refresh) {
            original.source_paced = true;
        } else if actual == 3 && capture_ticks == 2 && self.four_confirmed {
            original.source_paced = true;
            original.sync_interval = 2;
        } else {
            original.sync_interval = if actual == 3 { triple_interval(2) } else { sync_interval };
        }
        // There is no midpoint to submit on a cut. The usual 2x
        // last-submission shortcut would advance this image by 16.7 ms.
        if actual == 2 {
            original.grid_interval = Some(interval);
            // A blank submission interval can disturb driver VRR for
            // several more flips. Redraw the old scene at the unused
            // midpoint without delaying the cut or issuing another VFG job.
            if self.vfg_double()
                && (capture_ticks == 2 || original.source_paced && plan.is_none())
                && end > Instant::now() + interval
            {
                self.slots.push_back(Slot {
                    redraw: true,
                    source_paced: original.source_paced,
                    sync_interval: original.sync_interval,
                    grid_interval: original.grid_interval,
                    ..Slot::real(end - interval, before)
                });
            }
        }
        self.real_due = Some(end);
        self.slots.push_back(original);
    }

    fn schedule_file(
        &mut self,
        previous: Option<Rc<RealFrame>>,
        real: Rc<RealFrame>,
        release: Instant,
        timing: PairTiming,
    ) {
        let PairTiming { now, nominal_period, actual, capture, sync_interval, .. } = timing;
        // PTS and release already include playback speed. Reserve work once,
        // even when the upload overlaps the first CUDA phase.
        self.file_timing.decoded(real.arrival.saturating_duration_since(release));
        let end = release + self.file_timing.lookahead(nominal_period, actual, self.margins().lead);
        if let Some(trace) = &self.metrics.trace {
            trace.record("file_lookahead_us", qpc_now(), real.sequence, None, (end - release).as_micros() as u64);
        }
        let previous_due = self.real_due.replace(end);
        if self.slots.len() > 2 * actual as usize || self.slots.front().is_some_and(|s| s.due + capture * 2 < now) {
            if let Some(trace) = &self.metrics.trace {
                trace.record("file_queue_reset", qpc_now(), real.sequence, None, self.slots.len() as u64);
            }
            self.metrics.value.fallbacks.hit(Reason::FileReset);
            self.cancel_slots();
        }
        let first = self.slots.len();
        if let Some(previous) = previous {
            let gap = real.pts.saturating_sub(previous.pts);
            let start = previous_due.unwrap_or(end - gap);
            if start < end {
                let step = (end - start) / actual;
                for index in 1..actual {
                    let due = start + step * index;
                    if due + step / 2 > now {
                        self.slots.push_back(Slot::interpolate(
                            due,
                            previous.clone(),
                            real.clone(),
                            index as f32 / actual as f32,
                            actual,
                        ));
                    } else {
                        self.metrics.value.fallbacks.hit(Reason::FileLate);
                        self.metrics.value.skipped += 1;
                    }
                }
            } else {
                self.metrics.value.fallbacks.hit(Reason::FileLate);
                self.metrics.value.skipped += u64::from(actual - 1);
            }
        }
        self.slots.push_back(Slot::real(end, real));
        for slot in self.slots.range_mut(first..) {
            slot.sync_interval = sync_interval;
        }
    }

    fn take_pending_original(
        &mut self,
        previous: Option<&Rc<RealFrame>>,
        timing: PairTiming,
        carry_age: Option<Duration>,
        balanced_pair: bool,
        extend_burst: bool,
    ) -> Option<Slot> {
        let previous = previous?;
        let age = carry_age?;
        let PairTiming { capture, nominal_period, now, .. } = timing;
        self.slots.pop_back_if(|slot| {
            let limit = slot.reference.clock.arrival + age;
            let limit = if balanced_pair {
                limit.max(slot.due + capture).min(slot.reference.clock.arrival + capture * 4)
            } else if extend_burst {
                // At 4x the GPU budget can put an original beyond the old
                // period + one image limit. A slow copy is no reason to
                // discard an original whose flip has not even arrived.
                limit.max(slot.due + nominal_period / 16).min(slot.reference.clock.arrival + nominal_period * 2)
            } else {
                limit
            };
            slot.previous.is_none() && Rc::ptr_eq(&slot.reference, previous) && now < limit
        })
    }

    fn take_preceding_slot(
        &mut self,
        original: &Slot,
        timing: PairTiming,
        pace_burst: bool,
        requested: u32,
        balanced_pair: bool,
    ) -> Option<Slot> {
        let PairTiming { now, capture, .. } = timing;
        if pace_burst {
            // A fresh capture can arrive while the final phase is still waiting for a flip.
            return self.slots.pop_back_if(|last| {
                last.previous.is_some()
                    && last.submitted
                    && Rc::ptr_eq(&last.reference, &original.reference)
                    && now < original.due
            });
        }
        if requested != 2 {
            return None;
        }
        // Prefer an older original to the midpoint already in flight.
        if balanced_pair
            && self.real_due.is_some()
            && let Some(index) = self.slots.iter().rposition(|slot| {
                slot.previous.is_none()
                    && slot.reference.pts < original.reference.pts
                    && now < slot.reference.clock.arrival + capture * 4
            })
        {
            return self.slots.remove(index);
        }
        if !self.paced_pairs() {
            return None;
        }
        // Keep a submitted midpoint only until its original needs the refresh.
        self.slots.pop_back_if(|mid| {
            mid.previous.is_some()
                && mid.submitted
                && Rc::ptr_eq(&mid.reference, &original.reference)
                && mid.competitive.map_or(now < original.due, |window| now < window.deadline)
        })
    }

    fn schedule_deadline_pair(
        &mut self,
        now: Instant,
        period: Duration,
        previous: Option<Rc<RealFrame>>,
        real: Rc<RealFrame>,
    ) {
        let mut original = Slot::real(now, real.clone());
        let Some(previous) = previous else {
            self.replace_slots();
            self.last_locked_refresh = None;
            self.slots.push_back(original);
            return;
        };

        let prediction = self.competitive_budget.estimated();
        let use_grid = self.metrics.value.simulated_display_hz.is_none();
        let mut keep = false;
        let plan = if use_grid
            && self.metrics.value.display_lock.requested
            && self.live_source
            && self.settings.selected_multiplier() == 2
            && self.pair.is_some()
            && self.lock_recovery.can_try(now)
            && let Some(grid) = self.metrics.fixed_grid(now)
        {
            let waiting = self
                .slots
                .front()
                .filter(|slot| self.slots.len() == 1 && slot.previous.is_none())
                .and_then(|slot| slot.locked)
                .filter(|slot| slot.cutoff() > now && slot.release() <= now + grid.period);
            let last = waiting.map(|slot| slot.index).or(self.last_locked_refresh);
            let plan = LockedPair::measured(
                grid,
                now,
                period / 2,
                prediction,
                last,
                real.clock.arrival + period,
                self.margins(),
            );
            keep = waiting.is_some() && plan.is_some();
            plan
        } else {
            None
        };

        let locked = plan.as_ref().and_then(|p| p.interpolation);
        if !keep || locked.is_none() {
            self.replace_slots();
        }
        if locked.is_none() {
            self.last_locked_refresh = None;
            if use_grid && self.metrics.value.display_lock.requested {
                self.metrics.value.fallbacks.hit(Reason::Grid);
            }
        }

        // An infeasible lock or a pessimistic cost estimate may change the
        // deadline, never the number of jobs submitted for this pair.
        let mut generated = Slot::interpolate(now, previous, real, 0.5, 2);
        let window = if let Some((intermediate, following)) = locked {
            generated.lock_to(Some(intermediate));
            original.lock_to(Some(following));
            CompetitiveWindow { deadline: intermediate.cutoff(), original_after: following.release() }
        } else {
            let margin = self.margins();
            let refresh = use_grid.then(|| self.metrics.next_refresh(now, now + margin.lead)).flatten();
            CompetitiveWindow::measured(now, period / 2, refresh, prediction, margin.lead, margin.post)
        };
        if plan.is_some() && locked.is_none() || window.deadline.saturating_duration_since(now) < prediction {
            self.metrics.value.fallbacks.hit(Reason::PairCost);
        }
        generated.competitive = Some(window);
        if let Some(trace) = &self.metrics.trace {
            trace.record(
                "generation_deadline",
                trace.instant(window.deadline),
                generated.reference.sequence,
                generated.previous.as_ref().map(|frame| frame.sequence),
                0,
            );
        }
        self.slots.push_back(generated);
        self.slots.push_back(original);
    }
}
