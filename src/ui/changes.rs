//! Turn Win32 control notifications into committed settings changes.
//! Combo boxes can send intermediate selections while their popup is open.
use super::*;

fn selected_value<T: Copy>(control: HWND, choices: &[T]) -> Option<T> {
    choices.get(selection(control)?).copied()
}

impl App {
    pub(super) fn change(&mut self, id: usize, notification: usize) {
        if self.record.active() && !matches!(id, RECORD | SETTINGS | HUD_TAB..=LAST_TAB | PERFORMANCE | FULLSCREEN) {
            return;
        }
        if !self.control_committed(id, notification) {
            return;
        }
        let c = &self.controls;
        let before = self.config;
        let previous_page = self.page;
        let mut visual_only = false;
        match id {
            RECORD => {
                self.toggle_record();
                return;
            }
            PICK_VIDEO | PICK_CARD | PICK_STREAM | FILE_OPEN | FILE_CLOSE | VIDEO_STOP | PAIR | IMPORT | UNPAIR
            | STREAM | STREAM_STOP => {
                self.source_action(id);
                return;
            }
            SETTINGS => {
                if !self.record.active() {
                    self.record.refresh();
                    self.record_labels();
                    self.layout();
                    self.update_timer()
                }
                self.refresh_hardware(true);
                if !self.record.active() {
                    self.check_record_encoders();
                    self.update_timer();
                }
                self.settings_dialog(true);
                return;
            }
            HUD_TAB..=LAST_TAB => {
                let page = match id {
                    DASH_TAB => DASH_PAGE,
                    HUD_TAB => HUD_PAGE,
                    _ => id - TAB,
                };
                if page == self.page {
                    return;
                }
                self.page = page;
                if self.page == 0 && self.source == Source::Card && self.capture_panel.is_none() {
                    self.prepare_capture();
                }
                visual_only = true;
            }
            LANGUAGE => {
                let Some(language) = selected_value(c[LANGUAGE], &Language::ALL) else { return };
                if self.config.language == language {
                    return;
                }
                self.config.language = language;
                self.previous_transport = None;
                self.apply_theme();
                self.settings_dialog(false);
                if let Some(panel) = &mut self.capture_panel {
                    panel.translate(self.window, language);
                }
                visual_only = true;
            }
            INPUT => {
                if self.launch.simulation.is_none() {
                    if self.capture_preferences.selected.as_deref() == self.device_id() {
                        return;
                    }
                    self.capture_preferences.selected = self.device_id().map(str::to_owned);
                    if let Err(error) = self.capture_preferences.save() {
                        self.save_error(error);
                    }
                }
                self.prepare_capture();
            }
            CAPTURE_CANCEL => self.prepare_capture(),
            REFRESH => {
                self.refresh_sources();
                return;
            }
            RESOLUTION | RATE => {
                if let Some(panel) = &mut self.capture_panel {
                    panel.update(self.window, id);
                    for key in [RATE, FORMAT] {
                        c.enable(CAPTION + key, enabled(c[key]));
                    }
                }
                return;
            }
            START if self.source == Source::Card && self.worker.is_some() => {
                self.stop();
                self.tick();
                return;
            }
            CAPTURE_APPLY | START => {
                if self.source != Source::Card {
                    return;
                }
                self.capture_settings();
                if self.worker.is_none() {
                    self.start();
                }
                self.prepare_capture();
                self.tick();
            }
            PLAY_PAUSE | FILE_TOGGLE => {
                if let Some(file) = &self.file {
                    file.toggle();
                }
                return;
            }
            FPS_POSITION | FPS_SIZE => {
                if id == FPS_POSITION {
                    if let Some(position) = selected_value(c[id], &FpsPosition::ALL) {
                        self.config.fps_position = position;
                    }
                } else if let Some(size) = selected_value(c[id], &FpsSize::ALL) {
                    self.config.fps_size = size;
                }
                visual_only = true;
            }
            PERFORMANCE => {
                self.meters_open = !self.meters_open;
                self.update_timer();
                self.performance_label();
                self.update_meters();
                self.layout();
                return;
            }
            FULLSCREEN => {
                self.toggle_fullscreen();
                return;
            }
            NGU_IMPORT if self.config.video.upscaler == Upscaler::Ngu => {
                self.import_ngu();
                return;
            }
            _ => {
                if !self.change_processing(id) {
                    return;
                }
            }
        }
        self.finish_change(before, previous_page, visual_only);
    }

    // Some controls handle their notification immediately. Only committed
    // choices and clicks should reach the shared persistence and layout path.
    fn control_committed(&mut self, id: usize, notification: usize) -> bool {
        let c = &self.controls;
        if matches!(id, SOURCE | CONSOLE | SPEED | AUDIO_TRACK | STREAM_SIZE | STREAM_FPS | BITRATE | CODEC | PAD) {
            // A native combo may change its highlighted option several times
            // before confirmation. Never stop a live input on mere hover.
            match notification as u32 {
                CBN_SELENDOK => {}
                CBN_SELCHANGE if !combo_open(c[id]) => {}
                CBN_CLOSEUP if id == AUDIO_TRACK => return false,
                CBN_CLOSEUP => {
                    self.source_labels();
                    return false;
                }
                _ => return false,
            }
            if enabled(c[id]) {
                self.source_action(id);
            }
            return false;
        }
        if number_field(id).is_some() {
            if notification == EN_KILLFOCUS as usize {
                self.edit_number(id, true);
            } else if notification == EN_CHANGE as usize && unsafe { GetFocus() } == c[id] {
                self.edit_number(id, false);
            }
            return false;
        }
        if id == INPUT && notification == CBN_DROPDOWN as usize {
            self.refresh_sources();
            return false;
        }
        // Restyling an open popup or probing a card on every hover can move
        // its selection. Commit on confirmation or closed-menu key presses.
        let notification = match (id, notification as u32) {
            (LANGUAGE, CBN_DROPDOWN) | (LANGUAGE | INPUT, CBN_CLOSEUP) => {
                let saved = match id {
                    LANGUAGE => self.config.language.menu_index(),
                    _ => self.preferred_input(),
                };
                if selection(c[id]) != Some(saved) {
                    unsafe {
                        SendMessageW(c[id], CB_SETCURSEL, Some(WPARAM(saved)), None);
                    }
                }
                if id == LANGUAGE {
                    unsafe {
                        SendMessageW(c[id], CB_SETTOPINDEX, Some(WPARAM(0)), None);
                        // A font/layout change during SELENDOK can cause the native
                        // popup to restore its old selection after CLOSEUP returns.
                        if notification == CBN_CLOSEUP as usize {
                            let _ = PostMessageW(Some(self.window), WM_REFRESH_LANGUAGE, WPARAM(0), LPARAM(0));
                        }
                    }
                }
                return false;
            }
            (LANGUAGE | INPUT, CBN_SELCHANGE) if combo_open(c[id]) => return false,
            (LANGUAGE | INPUT, CBN_SELENDOK) => CBN_SELCHANGE as usize,
            _ => notification,
        };
        c.items().any(|(key, win, role)| {
            key == id
                && enabled(win)
                && notification
                    == if role == surface::Role::Choice { CBN_SELCHANGE as usize } else { BN_CLICKED as usize }
        })
    }

    fn change_processing(&mut self, id: usize) -> bool {
        let c = &self.controls;
        match id {
            UPSCALER => {
                if let Some(mode) = selected_value(c[id], &Upscaler::ALL)
                    && (mode != Upscaler::Vsr || self.vsr_available)
                {
                    if mode == Upscaler::Ngu {
                        self.ngu_imported = crate::ngu::load().is_some();
                    }
                    self.config.video.upscaler = mode;
                }
            }
            NGU_MODE => self.config.video.ngu_mode = selection(c[id]).unwrap_or(0) as u32,
            NGU_QUALITY => self.config.video.ngu_quality = selection(c[id]).unwrap_or(1) as u32 + 1,
            NGU_PRECISION => self.config.video.ngu_precision = selection(c[id]).unwrap_or(0) as u32,
            WHITE_BALANCE => {
                if let Some(mode) = selected_value(c[id], &WhiteBalance::ALL) {
                    self.config.white_balance = mode;
                    self.config.balance_view = BalanceView::Auto;
                }
            }
            BALANCE_STRENGTH => self.config.balance_strength = selection(c[id]).unwrap_or(4).min(4) as u32 * 25,
            BALANCE_VIEW => self.config.balance_view = selected_value(c[id], &BalanceView::ALL).unwrap_or_default(),
            LEVEL..=243 => self.config.video.quality = (id - LEVEL + 1) as u32,
            VSR_STANDARD => self.config.video.vsr_model = VsrModel::Standard,
            VSR_HIGH_BITRATE => self.config.video.vsr_model = VsrModel::HighBitrate,
            HDR => self.config.video.hdr = !self.config.video.hdr,
            AUTO_PEAK => self.config.video.auto_peak = !self.config.video.auto_peak,
            GENERATION => self.config.generation_enabled = !self.config.generation_enabled,
            HUD_ALL => self.config.hud = if self.config.hud == Hud::ALL { Hud::default() } else { Hud::ALL },
            HUD_LOCK => self.config.hud.lock = !self.config.hud.lock,
            HUD_DYNAMIC => self.config.hud.dynamic = !self.config.hud.dynamic,
            HUD_ANTI_FLICKER => self.config.hud.anti_flicker = !self.config.hud.anti_flicker,
            HUD_CROSSHAIR => self.config.hud.crosshair = !self.config.hud.crosshair,
            HUD_SUBTITLES => self.config.hud.subtitles = !self.config.hud.subtitles,
            VFG_PERFORMANCE if self.worker_settings().supports_vfg_indexing() => {
                self.config.vfg_performance = !self.config.vfg_performance
            }
            BACKEND => {
                if let Some(backend) = selected_value(c[BACKEND], &Backend::ALL)
                    && self.features.supports(backend)
                {
                    self.config.backend = backend;
                }
            }
            MULTIPLIER => {
                let xess = self.worker_settings().backend == Backend::Xess;
                let multiplier = selection(c[id]).unwrap_or(0) as u32 + 2;
                if xess {
                    self.config.xess_multiplier = multiplier;
                } else {
                    self.config.multiplier = multiplier;
                }
            }
            QUALITY if self.worker_settings().backend == Backend::Memc => {
                if let Some(preset) = selected_value(c[QUALITY], &MemcPreset::ALL) {
                    self.config.memc_preset = preset;
                }
            }
            QUALITY => self.config.quality = selection(c[QUALITY]).unwrap_or(1) as u32,
            MOTION => self.config.flow.enabled = selection(c[MOTION]) == Some(1),
            FLOW => {
                if let Some(provider) = selected_value(c[id], &FlowProvider::ALL) {
                    self.config.flow.provider = provider;
                }
            }
            FLOW_PRESET => {
                if let Some(preset) = selected_value(c[id], &FlowPreset::ALL) {
                    self.config.flow.set_preset(preset);
                }
            }
            FLOW_SCALE => {
                if let Some(scale) = selected_value(c[id], &FlowScale::ALL) {
                    self.config.flow.scale = scale;
                }
            }
            FLOW_OVERLAY => self.config.flow_overlay = !self.config.flow_overlay,
            NR_ENABLE => self.config.neural_rendering = !self.config.neural_rendering,
            NR => {
                if let Some(edition) = selected_value(c[NR], &NrEdition::ALL)
                    && edition.available(self.nr_editions)
                {
                    self.config.nr_edition = edition;
                }
            }
            NR_MOTION => self.config.nr_flow = selection(c[id]) == Some(1),
            NR_PRESET_A | NR_PRESET_B => {
                let edition = self.config.nr_edition.for_adapter(self.nr_editions);
                let preset = if id == NR_PRESET_A { NrPreset::A } else { NrPreset::B };
                self.config.set_nr_preset(edition, preset);
            }
            NR_STYLE => {
                if let Some(style) = selected_value(c[id], &NrStyle::ALL) {
                    self.config.nr_tuning.style = style;
                }
            }
            NR_MASK => self.config.nr_tuning.auto_skin_mask = !self.config.nr_tuning.auto_skin_mask,
            NR_SCALE => self.config.nr_scale = [50, 75, 100][selection(c[id]).unwrap_or(0)],
            DEDUP => {
                if let Some(mode) = selected_value(c[DEDUP], &DedupMode::ALL) {
                    self.config.dedup = mode;
                }
            }
            VSYNC => self.config.display_sync = DisplaySync::Vsync,
            VRR => self.config.display_sync = DisplaySync::Vrr,
            REFLEX => self.config.reflex = if self.config.reflex.enabled() { ReflexMode::Off } else { ReflexMode::On },
            _ => return false,
        }
        true
    }

    fn finish_change(&mut self, before: Settings, previous_page: usize, visual_only: bool) {
        if self.config.nr_edition != before.nr_edition
            || self.config.nr_presets != before.nr_presets
            || self.config.neural_rendering != before.neural_rendering
        {
            self.config.nr_revision += 1;
        }
        if self.config.video.upscaler != before.video.upscaler {
            self.vsr_fallback = false;
        }
        if self.config != before {
            self.persist(!visual_only);
            // Clear the previous target immediately and start fading its marker.
            if self.worker.is_some() && !vfg_notice::same_target(before, self.config) {
                self.update_output(Instant::now(), false);
            }
        }
        self.labels();
        let translated = self.config.language != before.language;
        if translated
            || previous_page != self.page
            || before.white_balance != self.config.white_balance
            || before.video.upscaler != self.config.video.upscaler
            || before.video.hdr != self.config.video.hdr
            || before.active_backend() != self.config.active_backend()
            || before.dedup != self.config.dedup
            || before.fps_position != self.config.fps_position
            || before.fps_size != self.config.fps_size
            || (self.page == NR_PAGE
                && (before.neural_rendering != self.config.neural_rendering || before.nr_flow != self.config.nr_flow))
        {
            self.layout();
        }
        if translated {
            self.tick();
        }
        if previous_page != self.page && (self.page == DASH_PAGE || previous_page == DASH_PAGE) {
            self.sync_dashboard();
            self.update_timer();
            self.update_meters();
        }
    }
}
