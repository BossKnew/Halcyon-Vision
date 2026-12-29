//! JSON diagnostics for playback and frame latency.
//! Preserve the field order, optional sections and numeric precision.
use super::*;
use std::fmt::{self, Display};

fn number(value: Option<f64>) -> impl Display {
    fmt::from_fn(move |out| match value {
        Some(value) => write!(out, "{value:.3}"),
        None => out.write_str("null"),
    })
}

fn tails(value: Option<[f64; 3]>) -> impl Display {
    fmt::from_fn(move |out| match value {
        Some([p50, p95, p99]) => write!(out, "{{ \"p50\": {p50:.3}, \"p95\": {p95:.3}, \"p99\": {p99:.3} }}"),
        None => out.write_str("null"),
    })
}

fn escape(text: &str) -> impl Display + '_ {
    fmt::from_fn(move |out| {
        for c in text.chars() {
            match c {
                '"' => out.write_str("\\\"")?,
                '\\' => out.write_str("\\\\")?,
                c if c.is_control() => write!(out, "\\u{:04x}", c as u32)?,
                c => out.write_char(c)?,
            }
        }
        Ok(())
    })
}

fn optional_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "null",
    }
}

impl Snapshot {
    pub fn json(&self, sustained: &crate::fallbacks::FallbackLog) -> String {
        let mut text = String::with_capacity(4096);
        self.write_summary(&mut text, sustained);
        self.write_processing(&mut text);
        self.write_display(&mut text);
        self.write_devices(&mut text);
        self.write_pacing(&mut text);
        self.write_reflex(&mut text);
        if let Some(audio) = &self.audio {
            Self::write_audio(&mut text, audio);
        }
        self.write_video(&mut text);
        text.push_str("\n  \"stages_ms\": {");
        for (index, ((_, key), pair)) in STAGES.iter().zip(self.stages).enumerate() {
            if index != 0 {
                text.push(',');
            }
            let _ = write!(text, "\n    \"{key}\": ");
            match pair {
                Some([p50, p95]) => {
                    let _ = write!(text, "[{p50:.3}, {p95:.3}]");
                }
                None => text.push_str("null"),
            }
        }
        text.push_str("\n  }\n}\n");
        text
    }

    fn write_summary(&self, text: &mut String, sustained: &crate::fallbacks::FallbackLog) {
        let _ = write!(text, "{{\n  \"captured\": {}, \"unique\": {},", self.captured, self.unique);
        let _ = write!(text, " \"presented\": {}, \"generated\": {},", self.presented, self.generated);
        let _ = write!(text, "\n  \"held\": {}, \"skipped\": {},", self.held, self.skipped);
        let _ = write!(text, " \"timeouts\": {}, \"smooth_fallbacks\": {},", self.timeouts, self.smooth_fallbacks);
        let _ = write!(
            text,
            "\n  \"capture_fps\": {:.3}, \"unique_fps\": {:.3}, \"present_fps\": {:.3},",
            self.capture_fps, self.unique_fps, self.present_fps
        );
        let _ = write!(
            text,
            "\n  \"display_fps\": {}, \"display_1_percent_low\": {}, \"first_frame_ms\": {},",
            number(self.display_fps),
            number(self.low_fps),
            number(self.first_frame_ms)
        );
        let _ = write!(
            text,
            "\n  \"backend_error\": \"{}\", \"capture_error\": \"{}\",",
            escape(&self.backend_error),
            escape(&self.detail)
        );
        for (key, log) in [("fallbacks", &self.fallbacks), ("sustained_fallbacks", sustained)] {
            let _ = write!(text, "\n  \"{key}\": {{ ");
            for (index, (reason, count)) in log.entries().enumerate() {
                if index != 0 {
                    text.push_str(", ");
                }
                let _ = write!(text, "\"{reason:?}\": {count}");
            }
            text.push_str(" },");
        }
    }

    fn write_processing(&self, text: &mut String) {
        let active = self.vfg_indexed
            && (self.vfg_feature_reuses != 0 || self.vfg_spatial_reuses != 0)
            && self.vfg_index_error.is_empty();
        let _ = write!(text, "\n  \"vfg_opportunities\": {},", self.vfg_opportunities);
        let _ = write!(
            text,
            "\n  \"vfg_pair_cache\": {{ \"backend\": \"Halcyon Boost {}\", \"active\": {active},",
            crate::BOOST_VERSION
        );
        let _ = write!(
            text,
            " \"collected_frames\": {}, \"feature_reuses\": {}, \"spatial_reuses\": {},",
            self.vfg_indexed_frames + self.vfg_timed_cache_frames,
            self.vfg_feature_reuses,
            self.vfg_spatial_reuses
        );
        let _ = write!(text, " \"error\": \"{}\" }},", escape(&self.vfg_index_error));
        let [width, height] = self.vfg_inference_size.unwrap_or_default();
        let _ = write!(
            text,
            "\n  \"vfg_native\": {{ \"indexed\": {}, \"indexed_frames\": {},",
            self.vfg_indexed, self.vfg_indexed_frames
        );
        let _ =
            write!(text, " \"input_pair_reuses\": {}, \"inference_size\": [{width}, {height}],", self.vfg_input_reuses);
        let _ = write!(
            text,
            " \"midpoint_reuses\": 0, \"feature_reuses\": {}, \"index_fallback\": \"{}\" }},",
            self.vfg_feature_reuses,
            escape(&self.vfg_index_error)
        );
        let nr = match self.nr_model.map(|m| m.edition) {
            Some(NrEdition::Official) => "nvidia",
            Some(NrEdition::Compatible) => "community_fp16",
            None => "off",
        };
        let preset = self.nr_model.map_or("null", |m| match m.preset {
            crate::settings::NrPreset::A => "\"A\"",
            crate::settings::NrPreset::B => "\"B\"",
        });
        let _ = write!(text, "\n  \"neural_rendering\": {{ \"backend\": \"{nr}\", \"preset\": {preset},");
        let _ = write!(text, " \"frames\": {}, \"error\": \"{}\" }},", self.nr_frames, escape(&self.nr_error));
        let _ = write!(
            text,
            "\n  \"shared_flow_pairs\": {}, \"flow_error\": \"{}\",",
            self.flow_usage.searches,
            escape(&self.flow_error)
        );
        let flow = &self.flow_usage;
        let _ = write!(
            text,
            "\n  \"flow_usage\": {{ \"active\": {}, \"contexts_created\": {}, \"nr_inputs\": {},",
            self.flow_active, flow.contexts, flow.nr_inputs
        );
        let _ = write!(
            text,
            " \"xess_inputs\": {}, \"xess_cached_inputs\": {}, \"overlay_draws\": {},",
            flow.xess_inputs, flow.xess_cached_inputs, flow.overlay_draws
        );
        let _ = write!(text, " \"reference_primes\": {} }},", flow.reference_primes);
        if let Some([state, confidence, edge_blend, support]) = self.balance_tint {
            let state = match state as u32 {
                1 => "yellow",
                2 => "green",
                3 => "neutral",
                4 => "pending",
                _ => "uncertain",
            };
            let _ = write!(text, "\n  \"white_balance_tint\": {{\"state\":\"{state}\",\"confidence\":{confidence:.3},");
            let _ = write!(
                text,
                "\"pending\":{},\"green_edge_blend\":{edge_blend:.3},\"aligned_weight\":{support:.2}}},",
                state == "pending"
            );
        }
    }

    fn write_display(&self, text: &mut String) {
        let composition = self.composition.map_or_else(|| "null".into(), |n| n.to_string());
        let _ = write!(text, "\n  \"fullscreen\": {}, \"dxgi_composition_mode\": {composition},", self.fullscreen);
        let driver = self.driver_vrr.map_or_else(
            || "null".into(),
            |v| {
                let mode = match v.mode {
                    None => "null",
                    Some(crate::gpu::VrrMode::Disabled) => "\"disabled\"",
                    Some(crate::gpu::VrrMode::Fullscreen) => "\"fullscreen\"",
                    Some(crate::gpu::VrrMode::WindowedAndFullscreen) => "\"windowed_and_fullscreen\"",
                };
                format!(
                    "{{\"supported\":{},\"possible\":{},\"requested\":{},\"active\":{},\"mode\":{mode}}}",
                    optional_bool(v.supported),
                    v.possible,
                    v.requested,
                    v.active
                )
            },
        );
        let _ = write!(
            text,
            "\n  \"monitor_hz\": {}, \"driver_vrr\": {driver}, \"vrr_active_samples\": {}, \"vrr_samples\": {},",
            number(self.monitor_hz),
            self.vrr_active_samples,
            self.vrr_samples
        );
        let sync = self.display_sync.map_or_else(|| "null".to_string(), |mode| format!("\"{}\"", mode.name()));
        let scanout = &self.scanout;
        let _ = write!(
            text,
            "\n  \"display_sync\": {sync}, \"display_refresh_hz\": {}, \"target_fps\": {},",
            number(self.display_refresh_hz),
            number(Some(self.target_fps))
        );
        let _ = write!(
            text,
            " \"requested_multiplier\": {}, \"effective_multiplier\": {},",
            self.requested_multiplier, self.effective_multiplier
        );
        let _ = write!(
            text,
            "\n  \"capture_replaced\": {}, \"competitive_fallbacks\": {},",
            self.capture_replaced, self.competitive_fallbacks
        );
        let s = &self.sampling;
        let _ = write!(
            text,
            concat!(
                "\n  \"sampling\": {{ \"picked\": {}, \"short_saved\": {}, \"early\": {}, \"late\": {}, ",
                "\"phase_adjustments\": {}, \"overflow\": {}, \"missing_ticks\": {}, \"pts_jitter\": {}, ",
                "\"static_holds\": {}, \"deferred\": {}, \"max_defer_us\": {} }},"
            ),
            s.picked,
            s.saved,
            s.early,
            s.late,
            s.adjustments,
            s.overflow,
            s.missing,
            s.pts_jitter,
            s.holds,
            s.deferred,
            s.max_defer_us
        );
        let _ = write!(text, "\n  \"original_submit_ms\": {},", tails(self.original_submit_ms));
        let _ = write!(
            text,
            "\n  \"scanout\": {{ \"original_ms\": {}, \"original_frames\": {},",
            tails(scanout.original_ms),
            scanout.original_frames
        );
        let _ = write!(
            text,
            " \"generated_frames\": {}, \"known_dropped\": {}, \"ambiguous_intervals\": {},",
            scanout.generated_frames, scanout.dropped, scanout.ambiguous_intervals
        );
        let _ = write!(
            text,
            " \"observed_fps\": {}, \"repeated_refreshes\": {}, \"max_poll_gap_ms\": {},",
            number(scanout.observed_fps),
            scanout.repeated_refreshes,
            number(scanout.max_poll_gap_ms)
        );
        let _ = write!(
            text,
            " \"sample_overruns\": {}, \"discontinuities\": {} }},",
            scanout.sample_overruns, scanout.discontinuities
        );
    }

    fn write_devices(&self, text: &mut String) {
        let _ = write!(
            text,
            "\n  \"completed_uploads\": {{ \"direct\": {}, \"staged\": {} }},",
            self.direct_uploads, self.staged_uploads
        );
        let [slots, commands, slot_high, command_high, slots_busy, commands_busy, waits, bytes] = self.pool;
        let adapter = (self.adapter_id != 0)
            .then(crate::gpu::adapters)
            .and_then(|list| list.into_iter().find(|a| a.luid == self.adapter_id));
        let gpu = escape(adapter.as_ref().map_or("", |a| a.name.as_str()));
        let backend = self.active_backend.map_or("off", Backend::label);
        let [w, h] = self.output_size;
        let _ = write!(
            text,
            "\n  \"adapter_fallback\": {}, \"gpu\": \"{gpu}\", \"active_backend\": \"{backend}\",",
            self.adapter_fallback
        );
        let _ = write!(text, " \"output_size\": [{w}, {h}],");
        if let Some(source) = self.source {
            let _ = write!(
                text,
                "\n  \"input_size\": [{}, {}], \"input_rate\": {:.4},",
                source.width,
                source.height,
                source.rate.fps()
            );
            if let Some(cfg) = self.applied_settings.filter(|_| self.active_backend == Some(Backend::Memc)) {
                let [gw, gh] = cfg.memc_preset.guide(source.width, source.height);
                let _ =
                    write!(text, "\n  \"memc_preset\": \"{}\", \"memc_guide\": [{gw}, {gh}],", cfg.memc_preset.name());
            }
        }
        let _ = write!(text, "\n  \"gpu_pool\": {{ \"slots\": {slots}, \"allocators\": {commands},");
        let _ = write!(text, " \"slot_high_water\": {slot_high}, \"allocator_high_water\": {command_high},");
        let _ = write!(text, " \"slot_exhaustions\": {slots_busy}, \"allocator_exhaustions\": {commands_busy},");
        let _ = write!(text, " \"source_fence_waits\": {waits}, \"free_bytes_at_probe\": {bytes} }},");
        if let Some(d) = self.decoder {
            let _ = write!(
                text,
                "\n  \"file_decoder\": {{\"path\":\"{}\",\"texture_frames\":{},",
                if d.hardware { "d3d12va" } else { "software" },
                self.decoded_textures
            );
            let _ = write!(
                text,
                "\"software_fallback\":{},\"damaged_skipped\":{},\"decoder_resets\":{}}},",
                d.fallback, d.skipped, d.resets
            );
        }
    }

    fn write_pacing(&self, text: &mut String) {
        let [interval, flags] = self
            .present_options
            .map_or_else(|| ["null".into(), "null".into()], |options| options.map(|value| value.to_string()));
        let lock = &self.display_lock;
        let _ = write!(text, "\n  \"dxgi_excess_present_credits\": {},", self.excess_present_credits);
        let _ = write!(
            text,
            "\n  \"display_lock\": {{ \"requested\": {}, \"prepared\": {}, \"submitted\": {},",
            lock.requested, lock.prepared, lock.submitted
        );
        let _ = write!(
            text,
            " \"confirmed\": {}, \"missed\": {}, \"fallbacks\": {},",
            lock.confirmed, lock.missed, lock.fallbacks
        );
        let _ = write!(text, " \"suspensions\": {} }},", lock.suspensions);
        let _ = write!(
            text,
            "\n  \"generated_ready_to_scanout_ms\": {}, \"first_generated_ms\": {},",
            tails(self.scanout.generated_ready_ms),
            number(self.first_generated_ms)
        );
        let _ = write!(text, " \"first_continuous_fg_ms\": {},", number(self.first_continuous_fg_ms));
        let _ = write!(
            text,
            "\n  \"simulated_display_hz\": {}, \"competitive_budget_skips\": {},",
            number(self.simulated_display_hz),
            self.competitive_budget_skips
        );
        let _ = write!(text, " \"competitive_recoveries\": {},", self.competitive_recoveries);
        let _ = write!(
            text,
            "\n  \"sync_interval\": {interval}, \"present_flags\": {flags}, \"tearing_supported\": {},",
            self.tearing_supported
        );
    }

    fn write_reflex(&self, text: &mut String) {
        let reflex = &self.reflex;
        let details = reflex.details;
        let flag = |value: i32| match value {
            0 => "false",
            1 => "true",
            _ => "null",
        };
        let driver_sample = |value: u64| number((details.reported_frame != 0).then_some(value as f64 / 1000.0));
        let _ = write!(text, "\n  \"scanout_releases\": {},", self.scanout_releases);
        let _ = write!(
            text,
            "\n  \"reflex\": {{ \"requested\": \"{}\", \"state\": \"{}\", \"driver_enabled\": {},",
            reflex.requested.name(),
            details.state().name(),
            flag(details.driver_enabled)
        );
        let _ = write!(
            text,
            " \"driver_sleep\": {}, \"status\": {}, \"sleeps\": {},",
            flag(details.driver_sleep),
            details.status,
            details.sleeps
        );
        let _ = write!(
            text,
            " \"marked_presents\": {}, \"sleep_ms\": {}, \"last_driver_frame\": {},",
            details.presents,
            tails(reflex.sleep_ms),
            details.reported_frame
        );
        let _ = write!(
            text,
            " \"last_os_queue_ms\": {}, \"last_gpu_render_ms\": {} }},",
            driver_sample(details.os_queue_us),
            driver_sample(details.gpu_render_us)
        );
    }

    fn write_audio(text: &mut String, audio: &AudioReport) {
        let _ = write!(
            text,
            "\n  \"audio\": {{ \"delay_ms\": {}, \"video_delay_ms\": {}, \"av_offset_ms\": {},",
            number(audio.delay_ms),
            number(audio.video_delay_ms),
            number(audio.av_offset_ms)
        );
        let _ = write!(
            text,
            " \"av_offset_p95_abs_ms\": {}, \"av_offset_samples\": {}, \"input_frames\": {},",
            number(audio.av_offset_p95_abs_ms),
            audio.av_offset_samples,
            audio.input_frames
        );
        let _ = write!(
            text,
            " \"played_frames\": {}, \"underrun_frames\": {}, \"stream_reopens\": {},",
            audio.played_frames, audio.underrun_frames, audio.stream_reopens
        );
        let _ = write!(
            text,
            " \"buffer_frames\": {}, \"queue_target_frames\": {}, \"empty_wakes\": {},",
            audio.buffer_frames, audio.queue_target_frames, audio.empty_wakes
        );
        let _ = write!(
            text,
            " \"device_period_frames\": {}, \"file_prefetch_ms\": {},",
            audio.device_period_frames,
            number(audio.file_prefetch_ms)
        );
        let _ = write!(
            text,
            " \"embedded_clock_locked\": {}, \"embedded_correction_ms\": {},",
            optional_bool(audio.embedded_clock_locked),
            number(audio.embedded_correction_ms)
        );
        let _ = write!(
            text,
            " \"uncompensated_ms\": {}, \"compensation_limit_ms\": {}, \"history_limit_ms\": {},",
            number(audio.uncompensated_ms),
            number(audio.compensation_limit_ms),
            number(audio.history_limit_ms)
        );
        let _ = write!(
            text,
            " \"requested_period_frames\": {}, \"error\": \"{}\" }},",
            audio.requested_period_frames.map_or_else(|| "null".into(), |n| n.to_string()),
            escape(&audio.error)
        );
    }

    fn write_video(&self, text: &mut String) {
        let video = &self.rtx_video;
        if let Some(format) = self.source {
            use crate::video::{ColorInfo, Transfer};
            let transfer = match format.transfer {
                Transfer::Sdr => "SDR",
                Transfer::Pq => "PQ",
                Transfer::Hlg => "HLG",
            };
            let color = self.color;
            let _ = write!(
                text,
                "\n  \"native_video\": {{ \"input_format\": \"{}\", \"transfer\": \"{transfer}\",",
                format.pixel.label()
            );
            let _ = write!(
                text,
                " \"hdr10_plus\": {}, \"dolby_vision\": {}, \"max_cll\": {},",
                color.metadata & ColorInfo::HDR10_PLUS != 0,
                color.metadata & ColorInfo::DOLBY_VISION != 0,
                color.max_cll
            );
            let _ = write!(
                text,
                " \"mastering_nits\": {}, \"scene_nits\": {}, \"output\": \"{}\" }},",
                color.mastering_peak,
                color.scene_peak,
                if video.output_hdr { "HDR10" } else { "SDR" }
            );
        }
        let _ = write!(
            text,
            "\n  \"rtx_video\": {{ \"vsr_frames\": {}, \"hdr_frames\": {}, \"display_hdr\": {},",
            video.vsr_frames, video.hdr_frames, video.display_hdr
        );
        let _ = write!(
            text,
            " \"output_hdr\": {}, \"peak_nits\": {}, \"auto_peak\": {},",
            video.output_hdr,
            number(video.hdr_peak_nits.map(f64::from)),
            video.auto_peak
        );
        let _ = write!(
            text,
            " \"peak_fallback\": {}, \"vsr_error\": \"{}\", \"hdr_error\": \"{}\" }},",
            video.peak_fallback,
            escape(&video.vsr_error),
            escape(&video.hdr_error)
        );
        let spatial = &self.spatial_video;
        let _ = write!(
            text,
            "\n  \"spatial_video\": {{ \"filter\": \"{}\", \"upscaled_frames\": {},",
            spatial.filter.name(),
            spatial.upscaled_frames
        );
        let _ = write!(
            text,
            " \"sharpened_frames\": {}, \"nis_percent\": {}, \"nis_threads\": {},",
            spatial.sharpened_frames,
            number(spatial.sharpness.filter(|_| spatial.filter == Upscaler::Nis).map(f64::from)),
            number((spatial.filter == Upscaler::Nis && spatial.nis_threads != 0).then_some(spatial.nis_threads as f64))
        );
        let _ = write!(
            text,
            " \"fsr_attenuation\": {}, \"error\": \"{}\" }},",
            number(spatial.sharpness.filter(|_| spatial.filter == Upscaler::Fsr1).map(|x| f64::from(x) / 10.)),
            escape(&spatial.error)
        );
        if let Some([mode, quality, precision]) = spatial.ngu_settings {
            let mode = if mode == 0 { "standard" } else { "sharp" };
            let precision = ["auto", "fp16", "fp32"][precision as usize];
            let _ = write!(text, "\n  \"ngu\": {{ \"mode\": \"{mode}\", \"quality\": {quality},");
            let _ = write!(text, " \"requested_precision\": \"{precision}\" }},");
        }
    }
}
