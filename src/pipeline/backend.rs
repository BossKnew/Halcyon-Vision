//! Apply settings and manage the lifetime of GPU features across input and display changes.
use super::*;
use crate::storage::{runtime, video_cache};

impl Engine {
    pub(super) fn configure_reflex(&mut self) {
        let mode = self.settings.reflex;
        self.gpu.configure_reflex(mode, self.settings.active_backend() != Some(Backend::Xess));
        self.metrics.configure_reflex(mode);
        self.metrics.value.reflex.details = self.gpu.reflex_report();
    }

    pub(super) fn native_hdr(&self) -> bool {
        self.format.is_some_and(VideoFormat::is_hdr)
    }

    pub(super) fn unload_backend(&mut self) {
        self.pair = None;
        self.xess = None;
        self.xess_active = false;
        self.attempted = false;
        self.metrics.value.backend_error.clear();
    }

    pub(super) fn configure(&mut self, settings: Settings) {
        let backend = settings.active_backend();
        let reload_backend = requires_backend_reload(self.settings, settings)
            || (backend == Some(Backend::Xess)
                && self.settings.xess_multiplier != settings.xess_multiplier
                && self.xess.as_ref().is_none_or(|x| !xess_supported(settings.xess_multiplier, x.maximum)));
        let nr_changed = self.settings.neural_rendering != settings.neural_rendering
            || (settings.neural_rendering
                && (self.settings.nr_scale != settings.nr_scale
                    || self.settings.nr_model() != settings.nr_model()
                    || self.settings.nr_tuning != settings.nr_tuning));
        let xess_motion_changed = self.settings.flow.active() != settings.flow.active();
        let had_flow_demand = self.settings.needs_flow(self.metrics.value.nr_model.is_some(), self.xess.is_some());
        let flow_in_use = self.settings.needs_flow(self.metrics.value.nr_model.is_some(), true)
            || settings.needs_flow(settings.neural_rendering, true);
        let motion_changed = (flow_in_use && self.settings.flow != settings.flow)
            || self.settings.flow_overlay != settings.flow_overlay
            || (settings.neural_rendering && self.settings.nr_flow != settings.nr_flow);
        let timing_changed = self.settings.dedup != settings.dedup
            || self.settings.display_sync != settings.display_sync
            || (backend.is_some() && self.settings.selected_multiplier() != settings.selected_multiplier())
            || (backend == Some(Backend::Vfg) && self.settings.vfg_performance != settings.vfg_performance);
        let reflex_changed = self.settings.reflex != settings.reflex
            || (self.settings.active_backend() == Some(Backend::Xess)) != (backend == Some(Backend::Xess));
        let hud_changed = backend.is_some() && self.settings.hud != settings.hud;
        let retire_hud = self.settings.active_backend().is_some()
            && self.settings.hud.flags() != 0
            && (settings.hud.flags() == 0 || self.settings.active_backend() != backend);
        let video_changed = self.settings.video != settings.video;
        let balance_changed = self.settings.white_balance != settings.white_balance
            || self.settings.balance_view != settings.balance_view
            || self.settings.balance_strength != settings.balance_strength;
        let switch_balance = self.settings.white_balance != settings.white_balance
            && self.settings.white_balance != WhiteBalance::Off
            && settings.white_balance != WhiteBalance::Off;
        if balance_changed {
            self.metrics.value.balance_tint = None;
        }
        self.settings = settings;
        if reload_backend || timing_changed {
            self.metrics.value.vfg_index_error.clear();
            self.select_vfg_indexing(self.settings.selected_multiplier());
            self.reset_lock_feedback();
        }
        if reload_backend || timing_changed || reflex_changed || motion_changed {
            self.reset_timing();
            self.metrics.reset_latency_samples();
        } else if nr_changed || balance_changed || hud_changed {
            // Queued frames must share the same model, white balance and HUD masks.
            // Keep the capture cadence and display clock across a mode switch.
            let switch_pts = self.last_input_pts.or(self.balance_switch);
            self.discard_render_history();
            if switch_balance {
                self.balance_switch = switch_pts;
            }
            if balance_changed {
                self.gpu.reset_flow_history();
            }
            self.metrics.reset_latency_samples();
        }
        if retire_hud {
            self.gpu.retire_hud();
        }
        if reload_backend || timing_changed || nr_changed || balance_changed || motion_changed || video_changed {
            self.upload_path = Default::default();
            self.p010 = Default::default();
        }
        if reload_backend {
            self.unload_backend();
            if backend.is_none() {
                self.metrics.value.requested_multiplier = 1;
                self.metrics.value.effective_multiplier = 1;
            }
        }
        if self.format.is_some() && (nr_changed || motion_changed || reload_backend) {
            if nr_changed {
                self.configure_nr();
            }
            let needs_flow = self.settings.needs_flow(self.metrics.value.nr_model.is_some(), self.xess.is_some());
            if motion_changed
                || reload_backend
                || had_flow_demand != needs_flow
                || !self.metrics.value.flow_error.is_empty()
            {
                self.configure_flow();
            }
            if self.xess.is_some() && (xess_motion_changed || !self.metrics.value.backend_error.is_empty()) {
                self.configure_xess_motion();
            }
        }
        if reflex_changed {
            self.configure_reflex();
        }
        if video_changed && self.format.is_some() {
            for slot in &mut self.slots {
                slot.prepared = None;
            }
            self.configure_video();
            self.redraw_pending = true;
            self.last_xess = None;
        }
    }

    pub(super) fn configure_nr(&mut self) {
        let percent = if self.settings.neural_rendering { self.settings.nr_scale } else { 0 };
        let requested = self.settings.nr_model();
        let dir = runtime("dlss-nr");
        let cache = video_cache(self.simulated).join("nr");
        let stats = &mut self.metrics.value;
        let result = activate_nr(requested, stats.nr_model, |model| {
            self.gpu.configure_nr(percent, model, self.settings.nr_tuning, &dir, &cache)
        });
        stats.nr_error.clear();
        stats.nr_model = match result {
            NrActivation::Off => None,
            NrActivation::Active(model) => Some(model),
            NrActivation::Restored(restored, error) => {
                let fallback = NrFallback { requested, restored, revision: self.settings.nr_revision };
                fallback.apply(&mut self.settings, requested.edition);
                fallback.apply(&mut self.requested, requested.edition);
                stats.nr_fallback = Some(fallback);
                stats.nr_error = error;
                Some(restored)
            }
            NrActivation::Failed(error) => {
                stats.nr_error = error;
                None
            }
        };
        if let Some(trace) = &self.metrics.trace {
            trace.record("nr_model", qpc_now(), 0, None, stats.nr_model.map_or(0, |m| m.preset as u64));
        }
    }

    pub(super) fn configure_flow(&mut self) {
        let s = self.settings;
        let needed = s.needs_flow(self.metrics.value.nr_model.is_some(), self.xess.is_some());
        self.metrics.reset_flow_meter();
        self.metrics.value.flow_error =
            self.gpu.configure_flow(s.flow, needed, s.flow_overlay).err().unwrap_or_default();
        if let Some(trace) = &self.metrics.trace {
            let (active, usage) = self.gpu.flow_usage();
            trace.record(if active { "flow_active" } else { "flow_idle" }, qpc_now(), 0, None, usage.searches);
        }
    }

    fn configure_xess_motion(&mut self) {
        if let Some(xess) = &mut self.xess {
            self.metrics.value.backend_error = xess.set_motion(self.settings.flow).err().unwrap_or_default();
        } else {
            self.attempted = false;
            self.metrics.value.backend_error.clear();
        }
    }

    pub(super) fn configure_video(&mut self) {
        let cache = video_cache(self.simulated);
        self.video_init_error =
            self.gpu.configure_video(self.settings.video, &runtime("rtx-video"), &cache).err().unwrap_or_default();
        self.hdr_output_error.clear();
        self.hdr_retry = None;
        self.refresh_video();
    }

    pub(super) fn refresh_video(&mut self) {
        let config = self.settings.video;
        self.metrics.value.rtx_video.vsr_requested = config.upscaler == Upscaler::Vsr;
        self.metrics.value.rtx_video.hdr_requested = config.hdr;
        let ready = self.gpu.video_ready();
        if self.video_ready != ready {
            self.redraw_pending = true;
            self.last_xess = None;
            self.video_ready = ready;
        }
        let native = self.native_hdr();
        let last_peak = self.gpu.display_peak();
        let display_hdr = (native || config.hdr) && self.gpu.display_hdr();
        if display_hdr && last_peak != self.gpu.display_peak() && self.gpu.output_hdr() {
            self.redraw_pending = true;
        }
        let output_hdr = self.gpu.output_hdr();
        if (!display_hdr && !output_hdr) || self.hdr_retry.is_some_and(|at| Instant::now() >= at) {
            self.hdr_output_error.clear();
            self.hdr_retry = None;
        }
        // An HDR resize failure needs one immediate SDR fallback. If either
        // transition itself failed, leave the swap chain alone until retry.
        let want_hdr = if self.hdr_retry.is_some() {
            output_hdr
        } else {
            display_hdr && (native || ready & HDR != 0) && self.hdr_output_error.is_empty()
        };
        if want_hdr != output_hdr || self.gpu.proxy_size_changed() {
            if self.xess.take().is_some() {
                self.configure_flow();
                self.xess_active = false;
                self.attempted = false;
                self.metrics.reset_latency_samples();
            }
            self.last_xess = None;
            self.redraw_pending = true;
            self.reset_display_timing();
        }
        if want_hdr != output_hdr {
            match self.gpu.set_hdr(want_hdr) {
                Ok(()) if want_hdr || self.hdr_output_error.is_empty() => {
                    self.hdr_output_error.clear();
                    self.hdr_retry = None;
                }
                Ok(()) => self.hdr_retry = Some(Instant::now() + Duration::from_secs(2)),
                Err(message) => {
                    self.hdr_output_error = message;
                    self.hdr_retry = Some(Instant::now() + Duration::from_secs(2));
                }
            }
        }
        let video = &mut self.metrics.value.rtx_video;
        video.display_hdr = display_hdr;
        let source_peak = self.gpu.display_peak();
        video.auto_peak = config.hdr && !native && config.auto_peak;
        video.peak_fallback = video.auto_peak && display_hdr && source_peak == 0;
        video.hdr_peak_nits = (config.hdr && !native && display_hdr).then(|| config.output_peak(source_peak));
        video.output_hdr = self.gpu.output_hdr();
        video.vsr_error = if !video.vsr_requested {
            String::new()
        } else if !self.video_init_error.is_empty() {
            self.video_init_error.clone()
        } else {
            self.gpu.video_error(VSR)
        };
        video.hdr_error = if native {
            self.hdr_output_error.clone()
        } else if !config.hdr {
            String::new()
        } else if !self.video_init_error.is_empty() {
            self.video_init_error.clone()
        } else if !self.hdr_output_error.is_empty() {
            self.hdr_output_error.clone()
        } else {
            self.gpu.video_error(HDR)
        };
        let spatial = &mut self.metrics.value.spatial_video;
        spatial.sharpness = config.sharpness();
        spatial.ngu_settings =
            (config.upscaler == Upscaler::Ngu).then_some([config.ngu_mode, config.ngu_quality, config.ngu_precision]);
        spatial.filter = if config.upscaler.spatial() { config.upscaler } else { Upscaler::Off };
        spatial.error = if spatial.filter == Upscaler::Off {
            String::new()
        } else if !self.video_init_error.is_empty() {
            self.video_init_error.clone()
        } else {
            self.gpu.video_error(SPATIAL)
        };
    }

    pub(super) fn select_vfg_indexing(&mut self, multiplier: u32) {
        let wanted = self.settings.active_backend() == Some(Backend::Vfg)
            && self.settings.vfg_performance
            && self.settings.supports_vfg_indexing()
            && (multiplier >= 3 || (multiplier == 2 && self.settings.quality == 2))
            && self.metrics.value.vfg_index_error.is_empty();
        if self.index_wanted != wanted {
            self.index_wanted = wanted;
            if let Some(PairGenerator::Vfg(vfg)) = &self.pair {
                vfg.set_indexed(wanted);
            }
            if let Some(trace) = &self.metrics.trace {
                trace.record("vfg_index_mode", qpc_now(), 0, None, u64::from(wanted));
            }
        }
    }

    pub(super) fn load_backend(&mut self) {
        let backend = self.settings.active_backend();
        let desired_model = self.format.filter(|_| backend == Some(Backend::Vfg)).map(|format| VfgModel {
            hdr: format.is_hdr(),
            size: [format.width, format.height],
            quality: self.settings.quality,
        });
        if !self.xess_active
            && let Some(xess) = &self.xess
        {
            match xess.attach() {
                Ok(active) => {
                    self.xess_active = active;
                    if active {
                        self.xess_next_id = 1;
                        self.cancel_slots();
                        self.redraw_pending = true;
                        self.reset_display_timing();
                        self.metrics.reset_latency_samples();
                    }
                }
                Err(error) => {
                    self.metrics.value.backend_error = error;
                    self.xess = None;
                    self.configure_flow();
                }
            }
        }
        if let Some((model, worker)) = &mut self.load
            && let Some(result) = worker.poll()
        {
            let model = *model;
            let still_selected = Some(model) == desired_model;
            self.load = None;
            if still_selected {
                self.attempted = true;
                match result {
                    Ok(vfg) => {
                        // Queue the whole pair on CUDA. Each phase has its own output
                        // surface and fence, so scanout cannot stall the next phase.
                        vfg.batch_outputs();
                        vfg.set_indexed(self.index_wanted);
                        for slot in &mut self.slots {
                            if slot.generated.is_none() {
                                slot.submitted = false;
                            }
                        }
                        if let Some(trace) = &self.metrics.trace {
                            trace.record("vfg_native_load", qpc_now(), 0, None, u64::from(model.quality));
                        }
                        self.pair = Some(PairGenerator::Vfg(Box::new(vfg)));
                        self.metrics.value.backend_error.clear();
                    }
                    Err(error) => self.metrics.value.backend_error = error,
                }
            } else {
                self.attempted = false;
            }
        }
        if let Some(format) = self.format
            && self.metrics.value.first_frame_ms.is_some()
            && !self.attempted
        {
            match backend {
                Some(Backend::Vfg) if self.load.is_none() => {
                    let path = runtime("nvidia-vfg");
                    let model = desired_model.unwrap();
                    let worker =
                        self.gpu.load_vfg(&path, model.size, model.quality, model.hdr, self.metrics.trace.is_some());
                    self.load = Some((model, worker));
                    self.attempted = true;
                }
                Some(Backend::Memc) if self.load.is_none() => {
                    self.attempted = true;
                    let size = self.settings.memc_preset.guide(format.width, format.height);
                    match self.gpu.load_memc(size) {
                        Ok(memc) => self.pair = Some(PairGenerator::Memc(memc)),
                        Err(error) => self.metrics.value.backend_error = error,
                    }
                }
                Some(Backend::Xess) if self.load.is_none() => {
                    self.attempted = true;
                    match self.gpu.load_xess(
                        &runtime("intel"),
                        format.width,
                        format.height,
                        self.settings.xess_multiplier,
                    ) {
                        Ok(xess) if !xess_supported(self.settings.xess_multiplier, xess.maximum) => {
                            // Never attach an SDK session that would silently select fewer phases.
                            self.metrics.value.fallbacks.hit(Reason::XessLimit);
                            self.metrics.value.backend_error = format!(
                                "Intel XeSS-FG {}× requested, maximum {}×",
                                self.settings.xess_multiplier, xess.maximum
                            );
                        }
                        Ok(xess) => {
                            self.xess = Some(xess);
                            self.configure_flow();
                            self.configure_xess_motion();
                        }
                        Err(error) => self.metrics.value.backend_error = error,
                    }
                }
                _ => {}
            }
        }
    }
}
