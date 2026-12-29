//! Select the latest source sample, classify it and prepare the texture for scheduling.
use super::*;
use crate::gpu::PreviewDraw;

const BALANCE_TIME: Duration = Duration::from_millis(350);

impl Engine {
    fn live_cut_due(&self, frame: &CaptureFrame) -> Option<(Instant, Rc<RealFrame>)> {
        let tick = frame.format.rate.period();
        let ratio = vfg_sync_interval(tick, self.refresh);
        let four_refreshes = ratio == 2
            && (self.settings.selected_multiplier() == 4
                || (self.four_confirmed && self.settings.selected_multiplier() == 3));
        // Preserve the last original when a cut lands on a normal 2x
        // transport boundary, including the handoff to driver VRR.
        let fixed = self.fixed_pairs();
        let double = self.vfg_double() && ((ratio == 2 && fixed) || self.variable_vfg(tick * 2, self.refresh));
        if !self.paced_pairs()
            || self.dedup_mode(frame.format) != DedupMode::HalfRate
            || !(double || (fixed && (four_refreshes || ratio == 4 || self.pair_clock.fractional.active())))
        {
            return None;
        }
        let previous = self.latest_frame.as_ref()?;
        let gap = frame.pts.checked_sub(previous.pts)?;
        let due = self.real_due? + tick * 2;
        (gap.abs_diff(tick * 2) <= tick / 8 && due > frame.arrival && due <= frame.arrival + tick * 3)
            .then(|| (due, previous.clone()))
    }

    pub(super) fn frame_decision(&self, frame: &CaptureFrame, folded: u8) -> FrameDecision {
        let mode = self.dedup_mode(frame.format);
        let mut noise = self.noise;
        let tick = frame.format.rate.period();
        if let Some(stride) = mode.stride() {
            let mut sampler = self.fixed_rate.clone();
            // An early picture can take an idle display opportunity. Also
            // overlap its processing with a preceding, already prepared flip.
            let can_advance = self.slots.is_empty()
                || (self.slots.len() == 1
                    && self.paced_pairs()
                    && self.slots.front().is_some_and(|s| {
                        s.previous.is_none()
                            && self.output_due(s) <= frame.arrival + frame.copy_time + tick + self.margins().lead
                    }));
            let choice = sampler.select(frame, stride, folded, &mut noise, can_advance);
            return FrameDecision { noise, change: choice.change, fixed: Some((sampler, choice)) };
        }
        let mut change = self.last_sample.as_ref().map_or(Change::Unique, |last| {
            noise.compare(last, frame, self.last_input_pts.unwrap_or(last.pts), mode == DedupMode::Auto)
        });
        // Capture callbacks continued throughout the still. Show the returning
        // picture immediately instead of interpolating against a seconds-old image.
        if mode == DedupMode::Auto
            && change == Change::Unique
            && let Some((last, real)) = self.last_input_pts.zip(self.latest_frame.as_ref())
            && last.saturating_sub(real.pts) >= tick * 5
        {
            change = Change::Resume;
        }
        FrameDecision { noise, change, fixed: None }
    }

    pub(super) fn take_input(&mut self, feed: &Feed, period: Duration) -> (Sample, Option<ReflexInput>, InputSample) {
        if !(self.file_at_refresh()
            && self.xess_active
            && self.settings.flow.enabled
            && self.metrics.value.effective_multiplier > 1)
        {
            let reflex =
                self.settings.active_backend() != Some(Backend::Xess) && self.settings.reflex != ReflexMode::Bypass;
            let (sample, input) = feed.take(
                reflex.then_some(|frame: &CaptureFrame, folded| self.inspect_reflex_input(frame, folded, period)),
            );
            let source = if sample.folded == 0 { InputSample::Original } else { InputSample::Folded(sample.folded) };
            return (sample, input, source);
        }
        // XeLL can sleep for almost an entire source interval. Leave the file
        // sample in the mailbox so decoding can replace it before flow starts.
        let (sample, paced) = feed.take(Some(|candidate: &CaptureFrame, _| {
            if candidate.file_release.is_none() || self.format != Some(candidate.format) {
                return (None, false);
            }
            let (id, wait) = self.begin_xess(candidate.sequence);
            (id.map(|id| (candidate.sequence, id, wait, Instant::now())), true)
        }));
        if let Some((candidate, id, slept, ready)) = paced.flatten() {
            if let Some(frame) = &sample.frame
                && !sample.discontinuity
                && self.format == Some(frame.format)
                && frame.file_release.is_some()
            {
                if candidate != frame.sequence {
                    self.metrics.value.fallbacks.hit(Reason::Xell);
                    if let Some(trace) = &self.metrics.trace {
                        trace.record("xell_replaced", qpc_now(), frame.sequence, Some(candidate), u64::from(id));
                    }
                }
                // Count only the part of the wait that overlaps the chosen frame.
                let wait = slept.min(ready.saturating_duration_since(frame.arrival + frame.copy_time));
                return (sample, None, InputSample::PacedFile { id, wait });
            }
            if let Some(xess) = &self.xess {
                xess.abandon_frame(id);
            }
        }
        (sample, None, InputSample::Original)
    }

    fn inspect_reflex_input(
        &self,
        candidate: &CaptureFrame,
        folded: u8,
        capture_period: Duration,
    ) -> (ReflexInput, bool) {
        let inspected = Instant::now();
        let decision = self.frame_decision(candidate, folded);
        let dedup_time = inspected.elapsed();
        let take_latest = matches!(decision.change, Change::Unique | Change::Cut | Change::Still | Change::Resume);
        let (frame, slept) = if take_latest { self.gpu.begin_reflex(capture_period) } else { (None, None) };
        (
            ReflexInput { sequence: candidate.sequence, folded, inspected, decision, dedup_time, frame, slept },
            take_latest,
        )
    }

    fn begin_xess(&mut self, sequence: u64) -> (Option<u32>, Duration) {
        let Some(xess) = self.xess.as_ref().filter(|_| self.xess_active) else { return (None, Duration::ZERO) };
        let id = self.xess_next_id;
        self.xess_next_id = id.wrapping_add(1);
        if let Some(trace) = &self.metrics.trace {
            trace.record("xell_sleep_start", qpc_now(), sequence, None, u64::from(id));
        }
        let before_sleep = Instant::now();
        let result = xess.begin_frame(id);
        let wait = before_sleep.elapsed();
        if result.is_ok() {
            self.metrics.add(Stage::XellWait, wait);
        }
        match result.and_then(|_| xess.prepare_frame(id)) {
            Ok(()) => {
                if let Some(trace) = &self.metrics.trace {
                    trace.record("xell_frame", qpc_now(), sequence, None, u64::from(id));
                }
                (Some(id), wait)
            }
            Err(error) => {
                self.metrics.value.backend_error = error;
                self.xess_active = false;
                self.xess = None;
                self.configure_flow();
                self.cancel_slots();
                self.reset_display_timing();
                (None, Duration::ZERO)
            }
        }
    }

    pub(super) fn redraw_current(&mut self) {
        self.redraw_pending = false;
        if let Some(frame) = self.latest_frame.as_ref().cloned() {
            self.cancel_slots();
            let (id, _) = self.begin_xess(frame.sequence);
            self.slots.push_back(Slot::redraw(frame, id));
        }
    }

    fn upload_source(
        &mut self,
        frame: &CaptureFrame,
        change: Change,
        redraw: bool,
    ) -> Result<Option<(Texture, Option<PreparedPresent>)>, String> {
        let upload_qpc = self.metrics.trace.as_ref().map(|_| qpc_now());
        self.metrics.begin_upload(frame.sequence, frame.arrival.elapsed());
        if !self.live_source {
            self.metrics.value.decoder = Some(frame.pixels.decode);
        }
        let low_latency = self.low_latency_preview();
        let stage = if frame.pixels.surface.is_none() {
            let period = frame.format.rate.period();
            let now = Instant::now();
            let slack = self.slots.front().map_or(period, |s| self.output_due(s).saturating_duration_since(now));
            let supported = self.gpu.pool().0 & 2 != 0;
            if frame.format.pixel == crate::video::PixelFormat::P010 {
                self.p010.stage(frame.format.byte_len(), supported, slack, period)
            } else if low_latency {
                self.upload_path.stage_preview(supported, slack, period)
            } else {
                self.upload_path.stage(supported, slack, period)
            }
        } else {
            false
        };
        let mode = self.settings.white_balance;
        let previous = self.latest_frame.as_ref().map(|f| f.pts).or(self.balance_switch);
        let adaptation = match previous {
            Some(pts) if mode != WhiteBalance::Off && change != Change::Cut && frame.pts > pts => {
                let elapsed = frame.pts - pts;
                1.0 - (-elapsed.as_secs_f32() / BALANCE_TIME.as_secs_f32()).exp()
            }
            _ => 1.0,
        };
        let view = self.settings.balance_view;
        let strength = if view == crate::settings::BalanceView::Original {
            0.0
        } else {
            self.settings.balance_strength as f32 / 100.0
        };
        let began = (self.live_source && self.pair.is_some()).then(Instant::now);
        let draw = if !redraw
            && low_latency
            && self.slots.is_empty()
            && self.metrics.value.nr_model.is_none()
            && !self.settings.flow_overlay
            && mode == WhiteBalance::Off
            && frame.pixels.surface.is_none()
        {
            if self.metrics.trace.is_some() { PreviewDraw::CombinedWithTrace } else { PreviewDraw::Combined }
        } else {
            PreviewDraw::Separate
        };
        let texture = self.gpu.upload_frame(
            frame,
            stage,
            mode,
            adaptation,
            strength,
            view == crate::settings::BalanceView::Lock,
            draw,
        )?;
        if texture.is_some() && low_latency {
            self.preview.select_upload(!stage);
        }
        if texture.is_some()
            && self.balance_switch.is_some_and(|start| adaptation >= 1.0 || frame.pts >= start + BALANCE_TIME * 5)
        {
            self.balance_switch = None;
        }
        if let Some(start) = began
            && texture.is_some()
        {
            self.pair_clock.burst.uploaded(start.elapsed());
        }
        if let (Some(trace), Some(at)) = (&self.metrics.trace, upload_qpc) {
            let event = if texture.is_some() { "upload_start" } else { "upload_busy" };
            trace.record(event, at, frame.sequence, None, 0);
            if texture.is_some() {
                let submitted = qpc_now();
                trace.record("upload_submitted", submitted, frame.sequence, None, 0);
                if self.native_preview() {
                    let joined = matches!(texture, Some((_, Some(_))));
                    trace.record("native_upload", submitted, frame.sequence, Some(u64::from(stage)), u64::from(joined));
                }
            }
        }
        Ok(texture)
    }

    fn change_format(&mut self, frame: &CaptureFrame) -> Result<(), String> {
        self.metrics.value.playback_epoch += 1;
        self.reset_timing();
        // A color-only change rebuilds GPU history, but the HDMI audio timeline
        // keeps running. Do not anchor sound to the first, slow XeSS present.
        if !continuous_capture_clock(self.live_source, self.format, frame.format)
            && let Some(sync) = &self.audio_sync
        {
            self.video_delay.lost(sync);
        }
        self.unload_backend();
        let change_signal = self.format.is_none() || self.native_hdr() != frame.format.is_hdr();
        self.metrics.value.vfg_index_error.clear();
        self.index_wanted = false;
        if let Some(trace) = &self.metrics.trace {
            trace.record("input_transfer", qpc_now(), frame.sequence, None, frame.format.transfer as u64);
        }
        self.gpu.set_format(frame.format)?;
        self.metrics.value.nr_model = None;
        self.upload_path = Default::default();
        self.p010 = Default::default();
        self.format = Some(frame.format);
        self.metrics.value.source = Some(frame.format);
        if change_signal {
            let previous_video = self.settings.video;
            self.configure(self.requested.for_signal(self.native_hdr()));
            if previous_video == self.settings.video {
                self.configure_video();
            }
        }
        self.configure_nr();
        self.configure_flow();
        Ok(())
    }

    pub(super) fn accept(
        &mut self,
        frame: CaptureFrame,
        reflex: Option<ReflexInput>,
        source: InputSample,
    ) -> Result<(), String> {
        let folded = if let InputSample::Folded(n) = source { n } else { 0 };
        let format_changed = self.format != Some(frame.format);
        if format_changed {
            self.change_format(&frame)?;
        }
        let inspected = reflex
            .as_ref()
            .filter(|input| !format_changed && input.sequence == frame.sequence && input.folded == folded);
        let (decision, dedup_time, selected_at) = if let Some(input) = inspected {
            (input.decision.clone(), input.dedup_time, input.inspected)
        } else {
            let selected_at = Instant::now();
            (self.frame_decision(&frame, folded), selected_at.elapsed(), selected_at)
        };
        self.noise = decision.noise;
        let change = decision.change;
        let paced_wait = if let InputSample::PacedFile { wait, .. } = source { wait } else { Duration::ZERO };
        let queued = selected_at.saturating_duration_since(frame.arrival).saturating_sub(frame.copy_time + paced_wait);
        self.metrics.add(Stage::Queue, queued);
        self.metrics.add(Stage::Copy, frame.copy_time);
        self.metrics.add(Stage::Dedup, dedup_time);
        if let Some(trace) = &self.metrics.trace {
            trace.record(
                "dedup_done",
                trace.instant(selected_at) + trace.ticks(dedup_time),
                frame.sequence,
                None,
                match change {
                    Change::Repeat => 0,
                    Change::Unique => 1,
                    Change::Cut => 2,
                    Change::DisplayMapping => 3,
                    Change::GridSkip => 4,
                    Change::Still => 5,
                    Change::Resume => 6,
                },
            );
        }
        let observed_pts = frame.pts;
        let mut clock = OutputTime { pts: frame.pts, arrival: frame.arrival };
        let mut frame = frame;
        let sampler = decision.fixed.map(|(sampler, choice)| {
            self.metrics.value.sampling.add(choice.stats);
            let observed = frame.sequence;
            clock = choice.time;
            if let Some(saved) = choice.saved {
                frame = saved;
            }
            if choice.stats.picked != 0
                && let Some(trace) = &self.metrics.trace
            {
                trace.record("fixed_pick", qpc_now(), frame.sequence, Some(observed), clock.pts.as_micros() as u64);
            }
            sampler
        });
        self.metrics.value.color = frame.pixels.color;
        let cut_due = if change == Change::Cut { self.live_cut_due(&frame) } else { None };
        if change == Change::Resume {
            self.gpu.reset_flow_history();
            self.discard_render_history();
        } else if change == Change::Cut {
            if cut_due.is_some()
                || (frame.file_release.is_some()
                    && self.pair.is_some()
                    && self.last_sample.as_ref().is_some_and(|last| frame.follows(last)))
            {
                // A scene cut on a continuous timeline ends interpolation
                // across the cut. Older images still have valid display times.
                self.latest_frame = None;
                self.gpu.reset_flow_history();
            } else {
                self.reset_timing();
            }
        }
        if let Some(sampler) = sampler {
            self.fixed_rate = sampler;
        }
        self.last_input_pts = Some(observed_pts);
        // A still capture can otherwise stay on the first step of a fade
        // indefinitely. Repaint idle repeats without counting new originals
        // or generating motion between copies of the same picture.
        let fade_repeat = change == Change::Repeat
            && self.balance_switch.is_some()
            && self.slots.is_empty()
            && self.latest_frame.as_ref().is_some_and(|f| frame.pts >= f.pts + frame.format.rate.period() * 2);
        let redraw = source == InputSample::Redraw || fade_repeat;
        if !fade_repeat && matches!(change, Change::Repeat | Change::DisplayMapping | Change::GridSkip) {
            if change == Change::DisplayMapping
                && let Some(real) = self.latest_frame.as_ref()
            {
                self.gpu.update_display_light(&real.texture, &frame);
                self.last_sample = Some(frame);
                self.redraw_pending = true;
            }
            return Ok(());
        }
        if !redraw {
            self.metrics.value.unique += 1;
        }
        let (xess_id, xell_wait) = match source {
            InputSample::PacedFile { id, wait } => (Some(id), wait),
            _ => self.begin_xess(frame.sequence),
        };
        let reflex = reflex.and_then(|input| input.frame);
        if let Some(marker) = &reflex {
            if let Some(trace) = &self.metrics.trace {
                trace.record("reflex_frame", qpc_now(), frame.sequence, None, marker.id());
            }
            marker.prepare();
        }
        let reuse_still = change == Change::Still && self.balance_switch.is_none();
        let retained = self.latest_frame.as_ref().filter(|_| reuse_still);
        let (texture, prepared) = if let Some(still) = retained {
            if frame.format.is_hdr() {
                self.gpu.update_display_light(&still.texture, &frame);
            }
            (still.texture.clone(), None)
        } else {
            let Some((texture, prepared)) = self.upload_source(&frame, change, redraw)? else {
                self.metrics.value.fallbacks.hit(Reason::Upload);
                if let (Some(xess), Some(id)) = (&self.xess, xess_id) {
                    xess.abandon_frame(id);
                }
                self.metrics.value.skipped += 1;
                self.fixed_rate = FixedRate::default();
                return Ok(());
            };
            (Rc::new(texture), prepared)
        };
        let format = frame.format;
        let file_release = frame.file_release;
        // Held copies maintain the display grid. Only moving pictures establish
        // the game's rate and the VFG multiplier to resume after the still.
        if matches!(change, Change::Still | Change::Resume) {
            self.cadence.reanchor(clock.pts);
        } else if !redraw {
            self.cadence.observe(clock.pts);
        }
        let previous = self.latest_frame.as_ref().filter(|_| change != Change::Still && !redraw).cloned();
        let discontinuity = change == Change::Cut || previous.is_none();
        let mut vector_reference = None;
        let nr_active = self.metrics.value.nr_model.is_some();
        let flow_ok = self.metrics.value.flow_error.is_empty();
        self.metrics.value.nr_applied = false;
        if !reuse_still
            && ((nr_active && (!self.settings.nr_flow || flow_ok)) || (self.settings.flow_overlay && flow_ok))
        {
            let prior = previous.as_ref().filter(|_| !discontinuity).map(|f| (f.texture.as_ref(), f.sequence));
            let flags = match self.gpu.process_source(&texture, frame.sequence, prior, self.settings.nr_flow) {
                Ok(flags) => flags,
                Err(SourceError::Flow(message)) => {
                    let _ = self.gpu.configure_flow(self.settings.flow, false, false);
                    self.metrics.value.flow_error = message;
                    0
                }
                Err(SourceError::Nr { message, has_vectors }) => {
                    self.metrics.value.nr_model = None;
                    self.metrics.value.nr_error = message;
                    self.configure_flow();
                    u32::from(has_vectors)
                }
            };
            if flags & 1 != 0 {
                vector_reference = prior.map(|(_, id)| id);
            }
            self.metrics.value.nr_frames += u64::from(flags & 2 != 0);
            self.metrics.value.nr_applied = flags & 2 != 0;
        }
        // Use only successive accepted originals. Skipping a held image or
        // a redraw prevents a synthetic duplicate from confirming a fixed edge.
        let hud = self.settings.hud.flags();
        if hud != 0
            && (self.pair.is_some() || self.xess_active)
            && !discontinuity
            && !redraw
            && change != Change::Resume
            && let Some(prior) = &previous
            && !Rc::ptr_eq(&prior.texture, &texture)
        {
            self.gpu.protect_hud(&prior.texture, &texture, hud)?;
        }
        let real = Rc::new(RealFrame {
            sequence: frame.sequence,
            pts: frame.pts,
            arrival: frame.arrival,
            clock,
            texture,
            discontinuity,
            vector_reference,
            reflex,
            xell_wait,
        });
        self.last_sample = Some(frame);
        self.latest_frame = Some(real.clone());
        self.redraw_pending = false;
        if redraw {
            self.slots.push_back(Slot::redraw(real, xess_id));
            return Ok(());
        }
        self.schedule(FramePair {
            previous,
            real,
            prepared,
            format,
            file_release,
            cut_due,
            xess_id,
            nr_active,
            queue_delay: queued,
        });
        Ok(())
    }
}
