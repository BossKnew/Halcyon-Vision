//! Drive pending generation work and present only the front slot.
//! Keep deadlines, GPU completion and display receipts distinct.
use super::*;
use crate::gpu::Presentation;

impl Engine {
    pub(super) fn output(&mut self, now: Instant) -> Result<(), String> {
        self.present_blocked = false;
        if self.slots.front().is_some_and(|slot| slot.preview.is_some()) && self.metrics.fixed_grid(now).is_none() {
            self.reset_preview();
        }
        if let Some(slot) = self.slots.front()
            && let Some(target) = slot.locked
            && (self.metrics.fixed_grid(now).is_none() || (slot.previous.is_none() && now >= target.cutoff()))
        {
            self.fallback_display_lock(now);
        }
        let competitive_pair = self.slots.front().is_some_and(|slot| slot.competitive.is_some());
        self.output_slot(now)?;
        let now = Instant::now();
        if self
            .slots
            .front()
            .and_then(|slot| slot.competitive)
            .is_some_and(|window| now >= window.deadline || self.pair.is_none())
        {
            let expired = self.slots.pop_front().unwrap();
            if expired.submitted
                && expired.generated.is_none()
                && let Some(generator) = &self.pair
            {
                generator.discard();
            }
            if expired.locked.is_some() {
                self.fallback_display_lock(now);
            }
            self.competitive_budget.missed();
            self.metrics.value.fallbacks.hit(Reason::Late);
            if let Some(trace) = &self.metrics.trace {
                trace.record("generation_expired", qpc_now(), expired.reference.sequence, None, 0);
            }
            self.metrics.value.competitive_fallbacks += 1;
            self.metrics.value.skipped += 1;
            self.metrics.value.timeouts += 1;
            self.present_blocked = false;
            self.output_slot(now)?;
        } else if competitive_pair
            && self.slots.front().is_some_and(|slot| {
                slot.competitive.is_none() && (slot.locked.is_some() || self.output_due(slot) <= now)
            })
        {
            self.output_slot(now)?;
        }
        // Put the preceding original’s blit on the queue before launching CUDA on the next pair.
        if let Some(index) = self.generation_index()
            && (index > 0 || !self.slots[index].submitted)
        {
            self.produce(index, Instant::now());
        }
        Ok(())
    }

    pub(super) fn output_due(&self, slot: &Slot) -> Instant {
        // Driver VRR already allows the next image to flip immediately.
        // Reclaiming queue time here would compress every other interval.
        if slot.source_paced {
            return slot.due;
        }
        // These two deadlines already include the measured latch margin.
        // Reclaiming queue time independently pulls the original one refresh
        // ahead of its midpoint when inference needs most of an output tick.
        if let Some(interval) = slot.grid_interval {
            // Leave at least an eighth of a refresh past the previous
            // vblank. Preserve the grid and the original expiry.
            if slot.sync_interval == 1 {
                return slot.due;
            }
            let tick = interval / slot.sync_interval;
            // A grid-paced MEMC pair already has both GPU blits in
            // flight. Submit at the same point in each refresh, leaving
            // 3/8 of a tick for the compositor and the latch margin.
            if slot.sync_interval == 2 && matches!(self.pair, Some(PairGenerator::Memc(_))) {
                return slot.due + tick / 8;
            }
            let advance = if slot.feedback_paced { tick * 3 / 8 } else { tick / 4 };
            if slot.waits_for_receipt(self.settings.selected_multiplier()) && self.metrics.pending_scanout() {
                // An early permit means that a delayed query alone should
                // not push a ready frame out of its slot. At 2x/4x leave at
                // least 3/8 tick to flip even if no receipt arrives. At
                // 3x G2 can borrow one tick from the following original.
                if slot.prepared.is_some() && slot.early_permit {
                    return slot.due - advance;
                }
                return if slot.triple_middle() { slot.due - advance + tick } else { slot.due + tick / 8 };
            }
            if slot.triple_middle() {
                return triple_middle_release(slot.due - advance, tick, self.metrics.last_confirmed_interval());
            }
            return slot.due - advance;
        }
        // Keep the adaptive deadline available for a slow midpoint. Once a
        // full display interval has elapsed, a ready image can use this flip.
        let due = if slot.locked.is_none()
            && self.real_due.is_some()
            && self.settings.selected_multiplier() == 2
            && self.paced_pairs()
            && let Some((format, last)) = self.format.zip(self.metrics.last_submission())
        {
            let tick = if slot.refresh_paced {
                generation_period(self.metrics.value.target_fps)
            } else {
                format.rate.period()
            };
            // At one output per refresh the DXGI permit already spaces the pair.
            // Account for time DXGI has actually spent displaying earlier flips,
            // while retaining the original media deadline for a late midpoint.
            let advance = if slot.refresh_paced && !self.pace_vrr && self.refresh > self.metrics.value.target_fps * 1.9
            {
                // An extra refresh is available between outputs. Let a ready
                // midpoint use it without shortening the hard expiry window.
                self.pair_clock.display_credit.max(tick / 4)
            } else if slot.refresh_paced {
                self.pair_clock.display_credit
            } else {
                Duration::ZERO
            };
            (slot.due - advance).min(last + tick)
        } else if self.real_due.is_some()
            && self.paced_pairs()
            && self.metrics.value.effective_multiplier >= 3
            && (self.metrics.value.target_fps / self.refresh - 1.0).abs() <= 0.02
        {
            // At native refresh each VSync permit already spaces the burst.
            // Keep the full expiry window but never idle on a ready image.
            slot.due - generation_period(self.metrics.value.target_fps)
        } else {
            slot.due
        };
        let due = if self.paced_pairs()
            && !self.pace_vrr
            && slot.locked.is_none()
            && self.metrics.value.effective_multiplier > 1
            && let Some(grid) = self.metrics.fixed_grid(Instant::now())
        {
            // At 240 Hz a half-refresh can be too short for a flip that
            // overlaps the next 4K inference. Keep the same lead on every
            // phase, including the short middle gap of a 3x burst.
            let due = if slot.sync_interval > 1 && slot.feedback_paced { due - grid.period * 3 / 8 } else { due };
            fixed_release(grid, due, self.margins().lead)
        } else {
            due
        };
        self.scanout_hold.filter(|hold| hold.applies(slot)).map_or(due, |hold| due.max(hold.until))
    }

    fn produce(&mut self, index: usize, now: Instant) {
        if let Some(generator) = &self.pair {
            let slot = &self.slots[index];
            // A cost estimate is advisory. Let the real deadline decide
            // whether to retire a phase, including 2x High and 3x/4x phase 1.
            if !self.live_source
                && !slot.cost_reported
                && !slot.submitted
                && slot.fraction == 1.0 / slot.multiplier as f32
                && let Some(cost) = generator.as_vfg().and_then(Vfg::first_phase_time)
            {
                let tick = generation_period(self.metrics.value.target_fps);
                if (slot.multiplier == 2
                    && self.settings.quality == 2
                    && late_file_midpoint(now, slot.due, tick, cost, self.margins().lead))
                    || (slot.multiplier >= 3 && now + cost > slot.due + tick / 2)
                {
                    self.metrics.value.fallbacks.hit(Reason::FileCost);
                    self.slots[index].cost_reported = true;
                }
            }
            let paced = self.paced_pairs();
            let slot = &mut self.slots[index];
            let submitted = slot.submitted;
            match slot.update_generation(generator, now) {
                Ok(Some(millis)) => {
                    if !self.live_source
                        && slot.fraction == 1.0 / slot.multiplier as f32
                        && let Some((start, end)) = slot.generation_started.zip(slot.generation_ready)
                    {
                        self.file_timing.generated(end.saturating_duration_since(start));
                    }
                    if let PairGenerator::Memc(memc) = generator {
                        if let Some(trace) = &self.metrics.trace {
                            trace.record(
                                "memc_gpu_us",
                                qpc_now(),
                                slot.reference.sequence,
                                slot.previous.as_ref().map(|frame| frame.sequence),
                                (memc.gpu_ms.get() * 1000.0).round() as u64,
                            );
                        }
                    } else if let PairGenerator::Vfg(vfg) = generator {
                        let sample = vfg.last_sample();
                        self.metrics.value.vfg_indexed_frames += u64::from(sample.indexed);
                        self.metrics.value.vfg_timed_cache_frames += u64::from(sample.timed_cache);
                        self.metrics.value.vfg_input_reuses += u64::from(sample.input_reused);
                        self.metrics.value.vfg_feature_reuses += u64::from(sample.features_reused);
                        self.metrics.value.vfg_spatial_reuses += u64::from(sample.spatial_reused);
                        if let Some(trace) = &self.metrics.trace {
                            trace.record(
                                if sample.features_reused { "vfg_cached_phase_us" } else { "vfg_inference_us" },
                                qpc_now(),
                                slot.reference.sequence,
                                slot.previous.as_ref().map(|frame| frame.sequence),
                                (sample.gpu_ms * 1000.0).round() as u64,
                            );
                        }
                    }
                    self.metrics.add(Stage::Generation, Duration::from_secs_f64(millis / 1000.0));
                    if let Some((origin, ready)) = slot.burst_origin.zip(slot.generation_ready) {
                        self.pair_clock.burst.observe(slot.reference.sequence, ready.saturating_duration_since(origin));
                    }
                    if paced
                        && (slot.multiplier <= 2
                            || slot.fraction < 0.5
                            || (slot.multiplier == 3 && slot.fraction == 0.5))
                        && let Some(ready) = slot.generation_ready
                    {
                        self.pair_clock.observe(ready.saturating_duration_since(slot.reference.clock.arrival));
                    }
                    if let Some(trace) = &self.metrics.trace {
                        trace.record(
                            "generation_ready",
                            qpc_now(),
                            slot.reference.sequence,
                            slot.previous.as_ref().map(|frame| frame.sequence),
                            0,
                        );
                    }
                }
                Ok(None) => {
                    if !slot.submitted && now >= slot.due && slot.can_start_generation(now) {
                        self.metrics.value.fallbacks.note(Reason::BusyGeneration);
                    }
                }
                Err(error) => {
                    self.metrics.value.backend_error = error;
                    self.pair = None;
                }
            }
            if !submitted
                && slot.submitted
                && let Some(trace) = &self.metrics.trace
            {
                trace.record(
                    "generation_submitted",
                    qpc_now(),
                    slot.reference.sequence,
                    slot.previous.as_ref().map(|frame| frame.sequence),
                    (slot.fraction * 1000.0).round() as u64,
                );
            }
        }
    }

    fn output_slot(&mut self, now: Instant) -> Result<(), String> {
        let file_at_refresh = self.file_at_refresh();
        let margins = self.margins();
        let tick = self.refresh_period();
        if self.paced_pairs()
            && let Some((mid, original)) = self.slots.front().zip(self.slots.get(1))
            && mid.competitive.is_none()
            && mid.previous.is_some()
            && original.previous.is_none()
            && Rc::ptr_eq(&mid.reference, &original.reference)
            && now >= original.due
        {
            // A missed midpoint is a lower bound on readiness. Sampling only
            // completed jobs would keep the budget too short under load.
            if self.settings.selected_multiplier() == 2 && mid.generated.is_none() {
                self.pair_clock.observe(now.saturating_duration_since(mid.reference.clock.arrival));
            }
            if let Some(origin) = mid.burst_origin
                && mid.generated.is_none()
            {
                self.pair_clock.burst.observe(mid.reference.sequence, now.saturating_duration_since(origin));
            }
            if mid.submitted
                && mid.generated.is_none()
                && let Some(generator) = &self.pair
            {
                generator.discard();
            }
            if let Some(trace) = &self.metrics.trace {
                trace.record("generation_expired", qpc_now(), mid.reference.sequence, None, 0);
            }
            self.metrics.value.fallbacks.hit(Reason::Late);
            if mid.refresh_paced {
                self.competitive_budget.missed();
                self.metrics.value.competitive_fallbacks += 1;
            }
            self.metrics.value.timeouts += 1;
            self.slots.pop_front();
            self.slots.front_mut().unwrap().due = now;
            self.metrics.value.skipped += 1;
            self.present_blocked = false;
        }
        if !self.live_source
            && let Some(generator) = &self.pair
        {
            let grid = (self.present_mode() != DisplaySync::Vrr).then(|| self.metrics.fixed_grid(now)).flatten();
            let pending =
                (self.metrics.pending_scanout() && grid.is_some()).then(|| self.metrics.last_submission()).flatten();
            while self.slots.front().is_some_and(|slot| slot.previous.is_some() && now >= slot.due)
                && self
                    .slots
                    .get(1)
                    .is_some_and(|next| adapt::late_phase(now, next.due, tick, margins.lead, grid, pending))
            {
                let late = self.slots.pop_front().unwrap();
                if late.submitted && late.generated.is_none() {
                    generator.discard();
                }
                self.metrics.value.skipped += 1;
                self.metrics.value.timeouts += u64::from(late.generated.is_none());
                self.metrics.value.fallbacks.hit(Reason::FileLate);
                if let Some(trace) = &self.metrics.trace {
                    trace.record("file_interpolation_late", qpc_now(), late.reference.sequence, None, 0);
                }
            }
        }
        if self.slots.front().and_then(|slot| slot.competitive).is_some_and(|window| now >= window.deadline) {
            return Ok(());
        }
        if self.generation_index() == Some(0) {
            self.produce(0, now);
        }
        let Some(front) = self.slots.front() else { return Ok(()) };
        let due = self.output_due(front);
        let sync = self.present_mode();
        let memc = matches!(self.pair, Some(PairGenerator::Memc(_)));
        let ordered = (self.live_source || memc) && self.pair.is_some() && sync == DisplaySync::Vsync;
        // Retain final GPU timestamps even if a miss invalidated the refresh
        // grid. Those frames are particularly useful for diagnosing long tails.
        let trace_preview = self.metrics.trace.is_some() && self.native_preview() && !front.redraw;
        let slot = self.slots.front_mut().unwrap();
        let is_interpolation = slot.previous.is_some();
        let xess = self.xess.as_ref().zip(slot.xess_id).filter(|_| self.xess_active);
        let cached_match = !slot.redraw
            && slot
                .reference
                .vector_reference
                .zip(self.last_xess.as_ref())
                .is_some_and(|(id, previous)| id == previous.sequence);
        if xess.is_some()
            && !slot.submitted
            && self.metrics.value.flow_error.is_empty()
            && let Some(expires) = slot.flow_deadline
            && let Some(previous) = &self.last_xess
        {
            // XeLL may have paced us past the deadline. A free queue still
            // takes this pair immediately, without waiting on the CPU.
            match self.gpu.flow(&previous.texture, &slot.reference.texture, previous.sequence, slot.reference.sequence)
            {
                Ok(false) if now < expires => return Ok(()),
                Ok(started) => {
                    slot.submitted = started;
                    if started {
                        slot.generation_started = Some(Instant::now());
                    }
                }
                Err(error) => self.metrics.value.flow_error = error,
            }
        }
        let now = Instant::now();
        if slot.competitive.is_some_and(|window| now >= window.deadline || slot.generated.is_none()) {
            return Ok(());
        }
        if slot.locked.is_some_and(|target| now >= target.cutoff()) {
            return Ok(());
        }
        if (ordered || slot.locked.is_some() || slot.preview.is_some())
            && (!is_interpolation || slot.generated.is_some())
            && slot.prepared.is_none()
            && (now < due || slot.locked.is_some())
        {
            let texture = slot.generated.as_ref().unwrap_or(&slot.reference.texture);
            let began = Instant::now();
            slot.prepared = self.gpu.prepare_present(texture, &slot.reference.texture, sync, trace_preview)?;
            if slot.prepared.is_some() {
                self.display_cost.preblit(began.elapsed());
            }
            if slot.prepared.is_none() {
                if now >= due {
                    self.metrics.value.fallbacks.note(Reason::BusyDisplay);
                }
                self.present_blocked = true;
                return Ok(());
            }
            if slot.waits_for_receipt(self.settings.selected_multiplier())
                && let Some(tick) = slot.paced_tick()
            {
                slot.early_permit = Instant::now() + tick < slot.due;
            }
            if slot.locked.is_some() {
                self.metrics.value.display_lock.prepared += 1;
            }
            if let Some(trace) = &self.metrics.trace {
                trace.record(
                    "preblit",
                    qpc_now(),
                    slot.reference.sequence,
                    slot.previous.as_ref().map(|f| f.sequence),
                    0,
                );
            }
        }
        let now = Instant::now();
        if now < due || slot.locked.is_some_and(|target| now >= target.cutoff()) {
            return Ok(());
        }
        if is_interpolation && slot.generated.is_none() {
            let period = generation_period(self.metrics.value.target_fps);
            if now < slot.due + period && self.pair.is_some() {
                return Ok(());
            }
            if slot.submitted
                && let Some(generator) = &self.pair
            {
                generator.discard();
            }
            self.metrics.value.fallbacks.hit(Reason::Late);
            self.metrics.value.skipped += 1;
            self.metrics.value.timeouts += 1;
            self.slots.pop_front();
            return Ok(());
        }
        let began = Instant::now();
        let texture = slot.generated.as_ref().unwrap_or(&slot.reference.texture);
        let rendered = if let Some((xess, id)) = xess {
            let motion = if self.settings.flow.enabled && cached_match { 2 } else { u32::from(slot.submitted) };
            // A late or mismatched field invalidates just this pair. resetHistory
            // seeds the next pair with this original. Disabling XeSS loses it.
            let missing = self.settings.flow.enabled && motion == 0;
            xess.present(
                texture,
                slot.redraw || slot.reference.discontinuity || self.last_xess.is_none() || missing,
                motion,
                sync,
                slot.multiplier,
                id,
            )
        } else {
            let marker = (!slot.redraw && slot.generated.is_none()).then_some(slot.reference.reflex.as_ref()).flatten();
            // Repay a missed refresh with the optional extra original hold.
            // A second mandatory vblank after a late cross-adapter copy would
            // make every following flip late as well. MEMC already schedules
            // each picture on the source clock, so let the next flip catch up.
            let interval = if memc && slot.fractional_tick.is_none() {
                1
            } else if let Some(tick) = slot.fractional_tick {
                let spent = (now.saturating_duration_since(due).as_secs_f64() / tick.as_secs_f64()).round() as u32;
                slot.sync_interval.saturating_sub(spent).max(1)
            } else if slot.source_paced
                && slot.sync_interval == 2
                && now > due + generation_period(self.metrics.value.target_fps) * 3 / 8
            {
                1
            } else {
                slot.sync_interval
            };
            self.gpu.present(
                texture,
                &slot.reference.texture,
                sync,
                interval,
                slot.prepared.as_ref(),
                marker,
                trace_preview,
            )
        };
        let presentation = match rendered {
            Ok(value) => value,
            Err(error) if self.xess_active => {
                self.metrics.value.backend_error = error;
                self.xess = None;
                self.xess_active = false;
                self.configure_flow();
                self.reset_display_timing();
                self.metrics.reset_latency_samples();
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let Some(presentation) = presentation else {
            // No queue credit yet. Keep this slot and any prepared texture for the retry.
            if now >= slot.due {
                self.metrics.value.fallbacks.note(Reason::BusyDisplay);
            }
            self.present_blocked = true;
            return Ok(());
        };

        // A completed call retires the slot even if the driver queued no image.
        let finished = self.slots.pop_front().unwrap();
        if presentation.queued != 0 {
            if let Some(plan) = finished.preview
                && presentation.submitted_id != 0
            {
                self.preview.submitted(presentation.submitted_id, plan);
                if let Some(trace) = &self.metrics.trace {
                    trace.record(
                        "native_release",
                        trace.instant(plan.release),
                        finished.reference.sequence,
                        Some(plan.delay.as_micros() as u64),
                        presentation.submitted_id.into(),
                    );
                    trace.record(
                        "native_flip_target",
                        trace.instant(plan.target),
                        finished.reference.sequence,
                        Some(plan.refresh.into()),
                        presentation.submitted_id.into(),
                    );
                }
            }
            let original_after =
                self.record_presentation(&finished, presentation, began, margins, file_at_refresh, cached_match);
            if let Some(due) = original_after
                && let Some(original) = self.slots.front_mut()
            {
                original.due = original.due.max(due);
            }
        }
        Ok(())
    }

    fn record_presentation(
        &mut self,
        slot: &Slot,
        presentation: Presentation,
        began: Instant,
        margins: adapt::Margins,
        file_at_refresh: bool,
        cached_match: bool,
    ) -> Option<Instant> {
        let generated = slot.generated.is_some();
        if self.frequency > 0 && (!self.xess_active || presentation.generated > 0) {
            let elapsed = Duration::from_secs_f64(presentation.present_ticks as f64 / self.frequency as f64);
            if !self.xess_active && presentation.present_ticks > 0 {
                self.display_cost.submit(elapsed);
            }
            let stage = if self.xess_active { Stage::XessPresent } else { Stage::SyncPresent };
            self.metrics.add(stage, elapsed);
        }
        let now = Instant::now();
        let real = !slot.redraw && !generated && self.last_real != Some(slot.reference.sequence);
        let kind = if real {
            FrameKind::Original
        } else if generated {
            FrameKind::Generated
        } else {
            FrameKind::Held
        };
        let qpc = qpc_now();
        self.metrics.present(
            now,
            PresentFrame {
                kind,
                sequence: slot.reference.sequence,
                previous: slot.previous.as_ref().map(|frame| frame.sequence),
                arrival: slot.reference.arrival,
                generation_ready: slot.generation_ready,
                target_refresh: slot.locked.map(|target| target.index),
            },
            presentation,
            qpc,
            self.frequency,
        );
        self.track_submission(slot, presentation);
        let original_after = self.track_scanout_hold(slot, presentation, now, qpc, began, margins);
        if real {
            self.update_audio_delay(slot, presentation, now, qpc, began, file_at_refresh);
        }
        self.metrics.add(Stage::Present, began.elapsed());
        self.record_video_effects(presentation);
        if self.xess_active {
            self.record_xess(slot, presentation, cached_match, qpc);
        }
        self.count_frame(slot, real, presentation.generated);
        original_after
    }

    fn track_submission(&mut self, slot: &Slot, presentation: Presentation) {
        let generated = slot.generated.is_some();
        if let Some(tick) = slot.paced_tick()
            && self.settings.selected_multiplier() != 3
            && presentation.submitted_id != 0
        {
            let target = self.pair_clock.pacer.submitted(presentation.submitted_id, slot.due, tick, slot.sync_interval);
            // Compare the intended refresh with the DXGI receipt by present ID.
            // A clock correction and a late flip can have the same visible duration.
            if let Some(trace) = &self.metrics.trace {
                trace.record(
                    "fixed_flip_target",
                    trace.instant(target),
                    slot.reference.sequence,
                    Some(slot.sync_interval.into()),
                    presentation.submitted_id.into(),
                );
            }
        } else {
            self.pair_clock.pacer = ScanoutPacer::default();
        }
        if let Some(target) = slot.locked {
            self.last_locked_refresh = Some(target.index);
            self.scanout_hold = None;
            self.metrics.value.display_lock.submitted += 1;
            if let Some(trace) = &self.metrics.trace {
                trace.record(
                    "display_lock_present",
                    presentation.submit_qpc,
                    slot.reference.sequence,
                    slot.previous.as_ref().map(|frame| frame.sequence),
                    u64::from(target.index),
                );
            }
        }
        if generated
            && (slot.competitive.is_some() || slot.refresh_paced)
            && let Some((started, ready)) = slot.generation_started.zip(slot.generation_ready)
            && self.competitive_budget.complete(ready.saturating_duration_since(started))
        {
            self.metrics.value.competitive_recoveries += 1;
        }
    }

    // A midpoint may need to hold its original until the next refresh.
    fn track_scanout_hold(
        &mut self,
        slot: &Slot,
        presentation: Presentation,
        now: Instant,
        qpc: u64,
        began: Instant,
        margins: adapt::Margins,
    ) -> Option<Instant> {
        let generated = slot.generated.is_some();
        let submitted_at = || {
            let arrival = slot.reference.arrival;
            frame_age(now, arrival, presentation.submit_qpc, qpc, self.frequency).map_or(began, |age| arrival + age)
        };
        if generated
            && self.live_source
            && presentation.sync == DisplaySync::Vsync
            && (self.settings.selected_multiplier() == 2 || self.metrics.value.effective_multiplier == 2)
            && (self.metrics.value.target_fps / self.refresh - 1.0).abs() <= 0.02
        {
            // Give a late midpoint time to reach scanout. A matching DXGI
            // receipt releases its original immediately.
            let tick = generation_period(self.metrics.value.target_fps);
            let credit = if slot.refresh_paced { self.pair_clock.display_credit } else { Duration::ZERO };
            let spacing = (tick * 5 / 6).saturating_sub(credit).max(margins.lead);
            let submit = submitted_at();
            let ticks = if self.settings.selected_multiplier() == 2 && self.real_due.is_some() { 3 } else { 2 };
            let until = (submit + spacing).min(slot.reference.clock.arrival + tick * ticks - margins.lead);
            self.scanout_hold = (until > now).then_some(ScanoutHold {
                until,
                present_id: presentation.submitted_id,
                submitted_qpc: presentation.submit_qpc,
                original: Some(slot.reference.sequence),
            });
        }
        if generated
            && slot.multiplier == 2
            && slot.burst_origin.is_none()
            && let Some(interval) = slot.grid_interval
            && let Some(grid) = self.metrics.fixed_grid(now)
        {
            let arrival = slot.reference.clock.arrival;
            let submit = submitted_at();
            Some(follow_midpoint(grid, arrival, submit, interval, margins.cutoff))
        } else {
            slot.competitive.map(|window| window.original_after)
        }
    }

    fn update_audio_delay(
        &mut self,
        slot: &Slot,
        presentation: Presentation,
        now: Instant,
        qpc: u64,
        began: Instant,
        file_at_refresh: bool,
    ) {
        let Some(sync) = &self.audio_sync else { return };
        let age = frame_age(now, slot.reference.arrival, presentation.submit_qpc, qpc, self.frequency)
            .unwrap_or_else(|| now.saturating_duration_since(slot.reference.arrival));
        let refresh_period = self.refresh_period();
        let file_pairs_paced = file_at_refresh && self.pair.is_some() && self.metrics.value.effective_multiplier > 1;
        let (scanout, file_lead) = if file_pairs_paced {
            // Feeding earlier at the refresh ceiling can only add time in
            // the VSync queue. Advance decoding for the planned lookahead
            // and the observed submit-to-display delay, excluding that wait.
            let scheduled = slot.due.saturating_duration_since(slot.reference.arrival);
            let scanout = self.metrics.scanout_delay(now).unwrap_or(refresh_period);
            (scanout, Some(age.min(scheduled) + scanout))
        } else {
            let paced = file_at_refresh && self.xess_active && slot.xess_id.is_some();
            let scanout = if self.live_source && slot.refresh_paced && presentation.sync == DisplaySync::Vsync {
                self.metrics.scanout_delay(now).unwrap_or(refresh_period).min(refresh_period * 3)
            } else {
                refresh_period
            };
            let scanout = if paced { self.metrics.scanout_delay(now).unwrap_or(scanout) } else { scanout };
            let overlap =
                slot.generation_started.map_or(Duration::ZERO, |start| began.saturating_duration_since(start));
            let lead = paced.then(|| {
                self.file_timing.xell(
                    age,
                    slot.reference.xell_wait,
                    scanout,
                    refresh_period * slot.multiplier,
                    overlap,
                    self.settings.flow.enabled && slot.multiplier > 1,
                )
            });
            (scanout, lead)
        };
        self.video_delay.observe_present(sync, now, age + scanout, file_lead);
    }

    fn record_video_effects(&mut self, presentation: Presentation) {
        self.metrics.value.video_effects = presentation.video_effects;
        self.metrics.value.rtx_video.vsr_frames += u64::from(presentation.video_effects & VSR != 0);
        self.metrics.value.rtx_video.hdr_frames += u64::from(presentation.video_effects & HDR != 0);
        if presentation.video_effects & SPATIAL != 0 {
            let spatial = &mut self.metrics.value.spatial_video;
            let upscaled = presentation.video_effects & SPATIAL_UPSCALE != 0;
            spatial.upscaled_frames += u64::from(upscaled);
            spatial.sharpened_frames += u64::from(!upscaled);
            if !upscaled {
                self.metrics.value.fallbacks.note(Reason::Sharp);
            }
        }
    }

    fn record_xess(&mut self, slot: &Slot, presentation: Presentation, cached_match: bool, qpc: u64) {
        let interpolating =
            slot.multiplier > 1 && !slot.redraw && !slot.reference.discontinuity && self.last_xess.is_some();
        if interpolating {
            let motion_ready = !self.settings.flow.enabled || cached_match || slot.submitted;
            if motion_ready && presentation.generated + 1 < slot.multiplier {
                self.metrics.value.fallbacks.hit(Reason::XessShort);
            } else if !motion_ready && slot.flow_deadline.is_none() {
                self.metrics.value.fallbacks.hit(Reason::FlowReset);
            }
        }
        if slot.flow_deadline.is_some() && !slot.submitted && self.metrics.value.flow_error.is_empty() {
            self.metrics.value.fallbacks.hit(Reason::FlowLate);
            self.metrics.value.timeouts += 1;
            if let Some(trace) = &self.metrics.trace {
                trace.record(
                    "xess_flow_timeout",
                    qpc,
                    slot.reference.sequence,
                    self.last_xess.as_ref().map(|f| f.sequence),
                    u64::from(slot.multiplier),
                );
            }
        }
        self.last_xess = Some(slot.reference.clone());
    }

    fn count_frame(&mut self, slot: &Slot, real: bool, proxy_frames: u32) {
        let generated = slot.generated.is_some();
        let has_generated = generated || proxy_frames != 0;
        if self.metrics.value.first_frame_ms.is_none() {
            self.metrics.value.first_frame_ms = Some(self.process_start.elapsed().as_secs_f64() * 1000.0);
        }
        if has_generated && self.metrics.value.first_generated_ms.is_none() {
            self.metrics.value.first_generated_ms = Some(self.process_start.elapsed().as_secs_f64() * 1000.0);
        }
        if self.metrics.value.first_continuous_fg_ms.is_none() {
            if has_generated {
                self.last_generated_source = Some(slot.reference.sequence);
            }
            if real {
                if self.last_generated_source.take() == Some(slot.reference.sequence) {
                    self.consecutive_generated_sources += 1;
                    if self.consecutive_generated_sources == 3 {
                        self.metrics.value.first_continuous_fg_ms =
                            Some(self.process_start.elapsed().as_secs_f64() * 1000.0);
                    }
                } else {
                    self.consecutive_generated_sources = 0;
                }
            }
        }
        if generated {
            self.metrics.value.generated += 1;
        } else if self.last_real.replace(slot.reference.sequence) == Some(slot.reference.sequence) || slot.redraw {
            self.metrics.value.held += 1;
        }
        self.metrics.value.generated += u64::from(proxy_frames);
    }
}
