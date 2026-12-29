use super::*;
use surface::{TAB_ICONS, TABS, TITLES, enabled};

impl App {
    pub(super) fn performance_label(&self) {
        let (key, icon) = if self.meters_open { (Text::Collapse, 0xe76c) } else { (Text::Performance, 0xe9d9) };
        label(self.controls[PERFORMANCE], self.config.language.text(key));
        self.controls.state(PERFORMANCE, self.meters_open, icon);
    }

    pub(super) fn upscaler_labels(&self) {
        let c = &self.controls;
        let lang = self.config.language;
        let video = self.config.for_signal(self.native_hdr()).video;
        let vsr = self.vsr_available && video.upscaler == Upscaler::Vsr;
        let mut choices = Upscaler::ALL.map(|mode| mode.label(lang));
        let checking;
        if self.rtx_probe.is_some() {
            checking = format!("RTX VSR  ·  {}", lang.text(Text::Checking));
            choices[Upscaler::Vsr as usize] = &checking;
        }
        // Rebuilding the list after the background probe clears its selection.
        // Unblock a saved VSR choice before CB_SETCURSEL, including while pending.
        let locked = (!self.vsr_available).then_some(Upscaler::Vsr as usize);
        let selected = video.upscaler as usize;
        c.disable_option(UPSCALER, locked.filter(|&index| index != selected));
        combo(c[UPSCALER], &choices, selected);
        if locked == Some(selected) {
            c.disable_option(UPSCALER, locked);
        }
        let state = if self.ngu_imported { Text::Imported } else { Text::NotImported };
        label(c[NGU_STATUS], lang.text(state));
        c.check(NGU_STATUS, self.ngu_imported);
        label(c[NGU_IMPORT], lang.text(Text::ImportNgu));
        combo(c[NGU_MODE], &[lang.text(Text::VsrStandard), lang.text(Text::NguSharp)], video.ngu_mode as usize);
        let qualities = [Text::Low, Text::Medium, Text::High, Text::VeryHigh].map(|t| lang.text(t));
        combo(c[NGU_QUALITY], &qualities, video.ngu_quality as usize - 1);
        combo(c[NGU_PRECISION], &[lang.text(Text::Auto), "FP16", "FP32"], video.ngu_precision as usize);
        for id in [NGU_MODE, NGU_QUALITY, NGU_PRECISION] {
            c.field(id, video.upscaler == Upscaler::Ngu);
        }
        for (id, model) in [(VSR_STANDARD, VsrModel::Standard), (VSR_HIGH_BITRATE, VsrModel::HighBitrate)] {
            label(c[id], model.label(lang));
            let effective = if self.high_bitrate_available { video.vsr_model } else { VsrModel::Standard };
            c.check(id, model == effective);
            c.enable(id, vsr && (model == VsrModel::Standard || self.high_bitrate_available));
        }
        for i in 0..4 {
            label(c[LEVEL + i], &(i + 1).to_string());
            c.check(LEVEL + i, i + 1 == video.quality as usize);
            c.enable(LEVEL + i, vsr);
        }
    }

    pub(super) fn labels(&mut self) {
        let c = &self.controls;
        let lang = self.config.language;
        let file = self.file.is_some();
        let running = self.worker.is_some();
        let native = self.native_hdr();
        let current = self.worker_settings().for_signal(native);
        let generation = self.features.has_generation();
        let vfg_selected = generation && current.backend == Backend::Vfg;
        let memc = generation && current.backend == Backend::Memc;
        let xess_active = current.active_backend() == Some(Backend::Xess);
        let reflex = !xess_active && self.can_reflex();
        // The dashboard reports the effective mode used by the XeSS proxy.
        let sync = current.display_sync;
        let tr = |id, key| label(c[id], lang.text(key));
        label(c[BRAND], "Halcyon-Vision");
        tr(SETTINGS, Text::Settings);
        let capturing = self.source == Source::Card && running;
        tr(START, if capturing { Text::Stop } else { Text::Start });
        c.state(START, false, if capturing { surface::STOP_ICON } else { surface::PLAY_ICON });
        tr(TIMELINE, Text::Seek);
        self.performance_label();
        tr(FULLSCREEN, Text::Fullscreen);
        tr(EMPTY, if self.inputs.is_empty() && self.launch.simulation.is_none() { Text::NoInput } else { Text::Ready });
        if !file {
            self.previous_transport = None;
            tr(PLAY_PAUSE, Text::Play);
            c.state(PLAY_PAUSE, false, surface::PLAY_ICON);
            c.enable(PLAY_PAUSE, false);
            c.enable(SPEED, false);
            c.enable(TIMELINE, false);
            label(c[TIME], "–:–– / –:––");
            set_slider(c[TIMELINE], 0);
        }
        c.enable(START, self.source == Source::Card && (running || self.device_id().is_some()));
        if !combo_open(c[LANGUAGE]) {
            combo(c[LANGUAGE], &Language::ALL.map(Language::self_name), lang.menu_index());
        }
        for (i, key) in TABS.into_iter().enumerate() {
            tr(surface::tab_id(i), key);
            c.check(surface::tab_id(i), self.page == i);
        }
        tr(HEADING, TITLES[self.page]);
        c.state(HEADING, false, TAB_ICONS[self.page]);
        self.source_labels();

        for (id, key) in [
            (INPUT, Text::Device),
            (RESOLUTION, Text::Resolution),
            (RATE, Text::RefreshRate),
            (FORMAT, Text::CaptureFormat),
            (AUDIO, Text::CaptureAudio),
            (BACKEND, Text::Engine),
            (MULTIPLIER, Text::Factor),
            (QUALITY, Text::Quality),
            (MOTION, Text::Motion),
            (DEDUP, Text::DuplicateFrames),
            (FPS_POSITION, Text::FpsOverlay),
            (FPS_SIZE, Text::FpsSize),
            (FLOW, Text::Engine),
            (FLOW_PRESET, Text::FlowPreset),
            (FLOW_SCALE, Text::FlowScale),
            (NR_SCALE, Text::NrScale),
            (NR_MOTION, Text::NrMotion),
            (NR_STYLE, Text::NrStyle),
            (NR_PRESET_A, Text::ModelPreset),
            (VSR_STANDARD, Text::ModelPreset),
            (UPSCALER, Text::Upscaler),
            (WHITE_BALANCE, Text::WhiteBalance),
            (NGU_MODE, Text::NguMode),
            (NGU_QUALITY, Text::Quality),
            (NGU_PRECISION, Text::Precision),
            (LEVEL, Text::Quality),
            (BALANCED, Text::Latency),
            (SYNC_SECTION, Text::DisplaySync),
        ] {
            tr(CAPTION + id, key);
        }
        tr(REFRESH, Text::Refresh);
        tr(CAPTURE_APPLY, Text::Apply);
        tr(CAPTURE_CANCEL, Text::Cancel);
        let index = selection(c[INPUT]).unwrap_or_else(|| self.preferred_input());
        let inputs: Vec<_> = if self.launch.simulation.is_some() {
            vec![lang.text(Text::Simulated)]
        } else if self.inputs.is_empty() {
            vec![lang.text(Text::NoInput)]
        } else {
            self.inputs.iter().map(|i| i.name.as_str()).collect()
        };
        combo(c[INPUT], &inputs, index.min(inputs.len() - 1));
        c.field(INPUT, !running && !self.inputs.is_empty());
        c.enable(REFRESH, !running && self.media.is_some());
        let can_capture = !file && self.capture_panel.is_some();
        for id in [RESOLUTION, RATE, FORMAT, AUDIO] {
            if !can_capture {
                combo(c[id], &[lang.text(Text::Auto)], 0);
                c.field(id, false);
            } else if id == RATE || id == FORMAT {
                c.enable(CAPTION + id, enabled(c[id]));
            } else {
                c.field(id, true);
            }
        }
        c.enable(CAPTURE_APPLY, can_capture);
        c.enable(CAPTURE_CANCEL, can_capture);

        tr(GENERATION, Text::Generation);
        c.enable(GENERATION, generation);
        c.check(GENERATION, current.generation_enabled);
        tr(VFG_PERFORMANCE, Text::BoostAcceleration);
        let boost = vfg_selected && current.supports_vfg_indexing();
        c.enable(VFG_PERFORMANCE, boost);
        c.check(VFG_PERFORMANCE, boost && current.vfg_performance);
        let locked =
            Backend::ALL.into_iter().filter(|&b| !self.features.supports(b)).fold(0, |mask, b| mask | (1 << b as u32));
        c.disable_options(BACKEND, if generation { locked } else { 0 });
        if generation {
            let names = Backend::ALL.map(|backend| match backend {
                Backend::Vfg => lang.text(Text::VfgOption),
                _ => backend.label(),
            });
            combo(c[BACKEND], &names, current.backend as usize);
        } else {
            combo(c[BACKEND], &[lang.text(Text::Unavailable)], 0);
        }
        if memc {
            combo(c[MULTIPLIER], &["2×"], 0);
            combo(
                c[QUALITY],
                &[lang.text(Text::Performance), lang.text(Text::VsrStandard)],
                current.memc_preset as usize,
            );
        } else {
            combo(c[MULTIPLIER], &["2×", "3×", "4×"], current.selected_multiplier() as usize - 2);
            combo(c[QUALITY], &[Text::Low, Text::Medium, Text::High].map(|x| lang.text(x)), current.quality as usize);
        }
        if vfg_selected || memc {
            combo(c[MOTION], &[lang.text(Text::Auto)], 0);
        } else {
            combo(c[MOTION], &[lang.text(Text::Zero), lang.text(Text::Flow)], usize::from(self.config.flow.enabled));
        }
        let flow = self.config.flow;
        combo(c[FLOW], &FlowProvider::ALL.map(FlowProvider::label), flow.provider.index());
        let presets = FlowPreset::ALL.map(|preset| preset.label(flow.provider, lang));
        combo(c[FLOW_PRESET], &presets.each_ref().map(String::as_str), flow.preset() as usize);
        combo(c[FLOW_SCALE], &["100%", "50%", "25%"], FlowScale::ALL.iter().position(|s| *s == flow.scale).unwrap());
        tr(FLOW_OVERLAY, Text::FlowOverlay);
        c.check(FLOW_OVERLAY, current.flow_overlay);
        tr(NR_ENABLE, Text::EnableNr);
        c.check(NR_ENABLE, current.neural_rendering);
        c.enable(NR_ENABLE, self.nr_editions != 0);
        label(c[CAPTION + NR], "DLSS 5 NR");
        c.disable_option(
            NR,
            NrEdition::ALL.into_iter().position(|e| !e.available(self.nr_editions)).filter(|_| self.nr_editions != 0),
        );
        combo(
            c[NR],
            &[lang.text(Text::OfficialEdition), lang.text(Text::CompatibleEdition)],
            current.nr_edition as usize - 1,
        );
        c.field(NR, self.nr_editions != 0);
        for (id, key, preset) in [(NR_PRESET_A, Text::ClassicA, NrPreset::A), (NR_PRESET_B, Text::FastB, NrPreset::B)] {
            tr(id, key);
            c.check(id, current.nr_model().preset == preset);
            c.enable(id, current.neural_rendering);
        }
        combo(c[NR_MOTION], &[lang.text(Text::Zero), lang.text(Text::Flow)], usize::from(current.nr_flow));
        c.field(NR_MOTION, current.neural_rendering);
        combo(
            c[NR_SCALE],
            &["50%", "75%", "100%"],
            [50, 75, 100].iter().position(|&s| s == current.nr_scale).unwrap_or(0),
        );
        c.field(NR_SCALE, current.neural_rendering);
        let tuning = current.nr_tuning;
        combo(
            c[NR_STYLE],
            &[Text::DefaultStyle, Text::NaturalStyle, Text::CinematicStyle].map(|key| lang.text(key)),
            tuning.style as usize,
        );
        c.field(NR_STYLE, current.neural_rendering);
        tr(NR_MASK, Text::AutoSkinMask);
        c.check(NR_MASK, tuning.auto_skin_mask);
        c.enable(NR_MASK, current.neural_rendering);
        c.field(BACKEND, generation);
        c.field(MULTIPLIER, generation && !memc);
        c.field(QUALITY, vfg_selected || memc);
        c.field(MOTION, generation && current.backend == Backend::Xess);
        // Allow preconfiguration without enabling motion or changing the backend.
        for id in [FLOW, FLOW_PRESET, FLOW_SCALE] {
            c.field(id, true);
        }
        combo(c[DEDUP], &DedupMode::ALL.map(|mode| mode.label(lang)), current.dedup as usize);
        c.field(DEDUP, !file);
        let corners = [Text::Off, Text::TopLeft, Text::TopRight, Text::BottomLeft, Text::BottomRight];
        combo(c[FPS_POSITION], &corners.map(|key| lang.text(key)), current.fps_position as usize);
        combo(
            c[FPS_SIZE],
            &[Text::Large, Text::Medium, Text::Small].map(|key| lang.text(key)),
            current.fps_size as usize,
        );
        c.field(FPS_SIZE, current.fps_position != FpsPosition::Off);
        for (id, key, on) in [
            (HUD_ALL, Text::HudAll, current.hud == Hud::ALL),
            (HUD_LOCK, Text::HudLock, current.hud.lock),
            (HUD_DYNAMIC, Text::DynamicHud, current.hud.dynamic),
            (HUD_CROSSHAIR, Text::Crosshair, current.hud.crosshair),
            (HUD_SUBTITLES, Text::SubtitleHold, current.hud.subtitles),
            (HUD_ANTI_FLICKER, Text::AntiFlicker, current.hud.anti_flicker),
        ] {
            tr(id, key);
            c.check(id, on);
            c.enable(id, generation);
        }

        c.field(UPSCALER, !native);
        combo(c[WHITE_BALANCE], &WhiteBalance::ALL.map(|mode| mode.label(lang)), current.white_balance.index());
        combo(c[BALANCE_STRENGTH], &["0%", "25%", "50%", "75%", "100%"], (current.balance_strength / 25) as usize);
        combo(
            c[BALANCE_VIEW],
            &[Text::Auto, Text::BalanceLock, Text::OriginalView].map(|key| lang.text(key)),
            current.balance_view as usize,
        );
        self.upscaler_labels();
        let video = current.video;
        tr(HDR, Text::RtxHdr);
        c.check(HDR, video.hdr);
        c.enable(HDR, self.can_hdr());
        tr(AUTO_PEAK, if self.display_peak == 0 { Text::PeakFallback } else { Text::AutoPeak });
        c.check(AUTO_PEAK, video.auto_peak);
        c.enable(AUTO_PEAK, self.can_hdr() && video.hdr);
        let values = [video.output_peak(self.display_peak), video.middle_gray, video.contrast, video.saturation];
        let nr_values = [tuning.intensity, tuning.local_tone, tuning.local_structure, tuning.skin_structure];
        let fields =
            FIELDS.into_iter().zip(values).map(|(field, value)| (field, value, self.hdr_available && video.hdr));
        let nr_fields = NR_FIELDS.into_iter().zip(nr_values).map(|(field, value)| {
            (field, value, current.neural_rendering && (field.1 != NR_SKIN || tuning.auto_skin_mask))
        });
        let sharp = [
            (SHARP_FIELDS[0], video.nis_sharpness, video.upscaler == Upscaler::Nis),
            (SHARP_FIELDS[1], video.fsr_attenuation, video.upscaler == Upscaler::Fsr1),
        ];
        for ((key, id, _), value, editable) in fields.chain(nr_fields).chain(sharp) {
            tr(CAPTION + id, key);
            tr(id, key);
            c.field(id, editable);
            c.enable(id + 1, editable);
            set_slider(c[id], value);
            if !editable || unsafe { GetFocus() } != c[id + 1] {
                label(c[id + 1], &slider_text(id, value));
            }
        }

        for (id, key, selected, allowed) in [
            (BALANCED, Text::BalancedLatency, true, true),
            (VSYNC, Text::Vsync, sync == DisplaySync::Vsync, true),
            (VRR, Text::Vrr, sync == DisplaySync::Vrr, true),
            (REFLEX, Text::Reflex, reflex && current.reflex.enabled(), reflex),
        ] {
            tr(id, key);
            c.check(id, selected);
            c.enable(id, allowed);
        }
        let hint = match self.page {
            0 if file => Some(Text::FileClock),
            0 if self.device_id().is_none() => Some(Text::NoInput),
            1 | HUD_PAGE if !generation => Some(Text::GenerationUnavailable),
            HUD_PAGE => Some(Text::HudHint),
            1 if native && current.generation_enabled && !self.last.backend_error.is_empty() => {
                Some(Text::NativeFgFailed)
            }
            FLOW_PAGE if !self.last.flow_error.is_empty() => Some(Text::FlowUnavailable),
            NR_PAGE if self.nr_editions == 0 => Some(Text::NrUnavailable),
            IMAGE_PAGE if native => Some(Text::NativeHdr),
            1 if file => Some(Text::FileClock),
            IMAGE_PAGE
                if running
                    && (!self.last.rtx_video.vsr_error.is_empty() || !self.last.rtx_video.hdr_error.is_empty()) =>
            {
                Some(Text::RtxVideoUnavailable)
            }
            IMAGE_PAGE if !self.hdr_available => Some(Text::WindowsHdrOff),
            SYNC_PAGE if xess_active => Some(Text::ReflexXell),
            SYNC_PAGE if file => Some(Text::FileClock),
            _ => None,
        };
        if self.page == NR_PAGE && current.neural_rendering && !self.last.nr_error.is_empty() {
            label(c[HINT], &self.last.nr_error);
        } else if (self.page == FLOW_PAGE || (self.page == NR_PAGE && current.neural_rendering && current.nr_flow))
            && !self.last.flow_error.is_empty()
        {
            label(c[HINT], &format!("{} · {}", lang.text(Text::FlowUnavailable), self.last.flow_error));
        } else if self.page == FLOW_PAGE
            && hint.is_none()
            && self.last.flow_active
            && let Some(source) = self.last.source
        {
            let divisor = flow.scale as u32;
            label(
                c[HINT],
                &format!(
                    "{}  ·  {} × {}",
                    lang.text(Text::Flow),
                    source.width.div_ceil(divisor),
                    source.height.div_ceil(divisor)
                ),
            );
        } else {
            label(c[HINT], hint.map_or("", |key| lang.text(key)));
        }
        self.record_labels();
    }

    pub(super) fn display_changed(&mut self) {
        let (available, peak) = self.controls.hdr_output();
        let changed = self.hdr_available != available;
        if changed || self.display_peak != peak {
            self.hdr_available = available;
            self.display_peak = peak;
            if changed
                && self.config.video.hdr
                && let Some(worker) = &self.worker
            {
                worker.send(Command::Settings(self.worker_settings()));
            }
            self.labels();
            self.layout();
        }
    }

    pub(super) fn refresh_sources(&mut self) {
        if self.worker.is_some() || self.media.is_none() {
            return;
        }
        self.inputs = capture::inputs().unwrap_or_default();
        self.labels();
        let i = self.preferred_input();
        unsafe {
            SendMessageW(self.controls[INPUT], CB_SETCURSEL, Some(WPARAM(i)), None);
        }
        self.prepare_capture();
        self.labels();
    }

    pub(super) fn prepare_capture(&mut self) {
        self.capture_panel = None;
        if self.source != Source::Card || self.file.is_some() || self.page != 0 {
            return;
        }
        let Some(id) = self.device_id() else { return };
        let simulation = self.launch.simulation.is_some();
        let capabilities = if simulation {
            simulation::capabilities()
        } else if let Some(capture) = &self.capture {
            capture.capabilities.clone()
        } else {
            self.input().unwrap().capabilities().unwrap_or_default()
        };
        let endpoints = if simulation { Vec::new() } else { audio::endpoints().unwrap_or_default() };
        let preferences = self.capture_preferences.get(id);
        let mut panel = capture_panel::choices(self.config.language, capabilities, endpoints, preferences);
        panel.init(self.window);
        self.capture_panel = Some(panel);
    }

    pub(super) fn slider(&mut self, hwnd: HWND, notification: u32) {
        if hwnd == self.controls[TIMELINE] {
            self.timeline_changed(notification);
            return;
        }
        let Some((_, id, _)) =
            FIELDS.into_iter().chain(NR_FIELDS).chain(SHARP_FIELDS).find(|(_, id, _)| self.controls[*id] == hwnd)
        else {
            return;
        };
        if !enabled(hwnd) {
            return;
        }
        unsafe {
            let value = SendMessageW(hwnd, TBM_GETPOS, None, None).0 as i32;
            label(self.controls[id + 1], &slider_text(id, value));
            if matches!(id, NIS_SHARP | FSR_ATTENUATION) {
                // Preview on each thumb movement, write the profile only on release.
                let field = if id == NIS_SHARP {
                    &mut self.config.video.nis_sharpness
                } else {
                    &mut self.config.video.fsr_attenuation
                };
                let changed = *field != value;
                *field = value;
                if notification == TB_THUMBTRACK {
                    if changed && let Some(worker) = &self.worker {
                        worker.send(Command::Settings(self.worker_settings()));
                    }
                } else if notification != TB_THUMBPOSITION || changed {
                    self.persist(changed);
                }
            } else if notification != TB_THUMBTRACK {
                self.edit_number(id + 1, true);
            }
        }
    }

    pub(super) fn edit_number(&mut self, edit: usize, commit: bool) {
        let Some((_, id, (lo, hi))) = number_field(edit) else { return };
        let mut text = [0u16; 32];
        let len = unsafe { GetWindowTextW(self.controls[edit], &mut text) } as usize;
        let input = String::from_utf16_lossy(&text[..len]);
        let input = match id {
            NIS_SHARP => VideoEnhancement::decimal_ticks(&input, 1),
            FSR_ATTENUATION => VideoEnhancement::decimal_ticks(&input, 10),
            _ => input.trim().parse::<i32>().ok(),
        };
        let v = &mut self.config.video;
        // Moving the slider or editing its value overrides Auto. Merely
        // leaving the focused field must preserve the remembered manual value.
        if id == PEAK && v.auto_peak {
            let displayed = v.output_peak(self.display_peak);
            if input.is_none_or(|n| n == displayed || (!commit && !(lo..=hi).contains(&n))) {
                if commit {
                    label(self.controls[edit], &displayed.to_string());
                }
                return;
            }
        }
        let field = match id {
            FSR_ATTENUATION => &mut v.fsr_attenuation,
            NIS_SHARP => &mut v.nis_sharpness,
            PEAK => &mut v.peak,
            GRAY => &mut v.middle_gray,
            CONTRAST => &mut v.contrast,
            SATURATION => &mut v.saturation,
            NR_INTENSITY => &mut self.config.nr_tuning.intensity,
            NR_TONE => &mut self.config.nr_tuning.local_tone,
            NR_STRUCTURE => &mut self.config.nr_tuning.local_structure,
            NR_SKIN => &mut self.config.nr_tuning.skin_structure,
            _ => return,
        };
        let previous = *field;
        if let Some(value) = input.filter(|n| commit || (lo..=hi).contains(n)) {
            *field = value.clamp(lo, hi);
        }
        set_slider(self.controls[id], *field);
        if commit {
            label(self.controls[edit], &slider_text(id, *field));
        }
        let changed = previous != *field;
        let manual = id == PEAK && v.auto_peak;
        if manual {
            v.auto_peak = false;
            self.controls.check(AUTO_PEAK, false);
        }
        if changed || manual {
            self.persist(true);
        }
    }

    pub(super) fn restore_defaults(&mut self) -> std::io::Result<()> {
        let restart = self.capture.is_some()
            && (selection(self.controls[INPUT]) != Some(0)
                || self.device_id().is_some_and(|id| self.capture_preferences.get(id) != CaptureSettings::default()));
        if restart {
            self.stop();
        }
        let auto = self.adapters.first().map_or(0, |a| a.luid);
        let defaults = Settings {
            language: self.config.language,
            appearance: self.config.appearance,
            theme: self.config.theme,
            // Ignore a model failure still in flight for the previous configuration.
            nr_revision: self.config.nr_revision.wrapping_add(1),
            ..if auto == self.gpu_luid { self.defaults } else { hardware::profile(auto).2 }
        };
        let capture = CapturePreferences::default();
        // Keep the credentials tied to their original console.
        let remote = crate::remote::Config {
            host: self.remote.host.clone(),
            keys: self.remote.keys,
            model: if self.remote.keys.is_some() { self.remote.model } else { 0 },
            ..Default::default()
        };
        if self.launch.simulation.is_none() {
            let saved = defaults.save().and_then(|()| {
                capture
                    .save()
                    .and_then(|()| {
                        if remote == self.remote {
                            return Ok(());
                        }
                        remote.save().inspect_err(|_| {
                            let _ = self.capture_preferences.save();
                        })
                    })
                    .inspect_err(|_| {
                        let _ = self.saved_settings().save();
                    })
            });
            if let Err(error) = saved {
                if restart {
                    self.start();
                }
                return Err(error);
            }
        }
        if self.launch.simulation.is_none() {
            crate::recording::Config::default().save()?
        }
        self.record = recording::Recording::new(Default::default());
        self.config = defaults;
        self.remote = remote;
        if self.speed != NORMAL_SPEED {
            self.speed = NORMAL_SPEED;
            if let Some(file) = &self.file {
                file.set_speed(100);
            }
        }
        self.meters_open = false;
        self.capture_preferences = capture;
        unsafe {
            SendMessageW(self.controls[INPUT], CB_SETCURSEL, Some(WPARAM(0)), None);
        }
        if let Some((_, legacy)) = &mut self.rtx_probe {
            *legacy = Upscaler::Off;
        }
        self.vsr_fallback = false;
        self.refresh_hardware(false);
        self.settings_dialog(false);
        self.vfg_notice.interrupt();
        if restart {
            self.start();
        } else if let Some(worker) = &self.worker {
            worker.send(Command::Settings(self.worker_settings()));
        }
        self.prepare_capture();
        self.labels();
        self.layout();
        self.tick();
        Ok(())
    }

    pub(super) fn save_error(&self, error: std::io::Error) {
        let title = self.config.language.text(Text::SaveFailed);
        let text = format!("{title}\n{}\n{error}", crate::storage::data().display());
        dialog::error(Some(self.window), "Halcyon-Vision", &text);
    }

    pub(super) fn persist(&self, update_worker: bool) {
        if self.launch.simulation.is_none()
            && let Err(error) = self.saved_settings().save()
        {
            self.save_error(error);
        }
        if update_worker && let Some(worker) = &self.worker {
            worker.send(Command::Settings(self.worker_settings()));
        }
    }
}
