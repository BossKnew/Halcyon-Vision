use super::*;
use surface::{Role, measure, show};

pub(super) const MIN_WIDTH: i32 = 880;
pub(super) const MIN_HEIGHT: i32 = 500;
pub(super) const MAX_METER_WIDTH: i32 = 500;

pub(super) type Placement = (usize, i32, i32, i32, i32);

// Commit all outgoing and incoming sidebar controls together. Moving them one at
// a time can expose pieces of both pages between synchronous Windows paints.
fn place_controls(c: &Controls, old: &[Placement], new: &[Placement], dpi: i32) {
    let px = |n: i32| (n * dpi + 48) / 96;
    let mut changes = Vec::new();
    for (id, handle, role) in c.items() {
        let previous = old.iter().find(|p| p.0 == id);
        let next = new.iter().find(|p| p.0 == id);
        if previous == next {
            continue;
        }
        let mut flags = SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_DEFERERASE;
        // Keep video overlays above the nested swap chain.
        if !matches!(id, RECORD | REC_NOTE | FULLSCREEN_HINT | PERFORMANCE_HINT | RATE_WARNING | FPS_OVERLAY)
            || next.is_none()
        {
            flags |= SWP_NOZORDER;
        }
        if let Some(&(_, x, y, w, h)) = next {
            let h = if id == LANGUAGE {
                h + Language::ALL.len() as i32 * px(32) + px(6)
            } else if role == Role::Choice {
                px(340)
            } else {
                h
            };
            let flags = if previous.is_none() { flags | SWP_SHOWWINDOW } else { flags };
            changes.push((handle, x, y, w.max(0), h.max(0), flags));
        } else {
            changes.push((handle, 0, 0, 0, 0, flags | SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW));
        }
    }
    if changes.is_empty() {
        return;
    }
    unsafe {
        let batch = BeginDeferWindowPos(changes.len() as i32).and_then(|mut batch| {
            for &(hwnd, x, y, w, h, flags) in &changes {
                batch = DeferWindowPos(batch, hwnd, None, x, y, w, h, flags)?;
            }
            EndDeferWindowPos(batch)
        });
        if batch.is_err() {
            for (hwnd, x, y, w, h, flags) in changes {
                let _ = SetWindowPos(hwnd, None, x, y, w, h, flags);
            }
        }
    }
}

impl App {
    fn place_fps(&self, image: RECT, bottom: i32, dpi: i32, placed: &mut Vec<Placement>) {
        let Some(text) = &self.fps_text else { return };
        let corner = self.config.fps_position;
        if corner == FpsPosition::Off {
            return;
        }
        let px = |n: i32| (n * dpi + 48) / 96;
        let width = image.right - image.left;
        let height = image.bottom - image.top;
        // At fullscreen fit one axis touches the monitor. Compare that axis
        // to keep the same proportions for wide and portrait sources alike.
        let scale = if self.fullscreen.is_none()
            && let Some(screen) = monitor_rect(self.window)
        {
            (width as f64 / (screen.right - screen.left) as f64)
                .max(height as f64 / (screen.bottom - screen.top) as f64)
                .min(1.0)
        } else {
            1.0
        };
        let scaled = |normal, minimum| ((px(normal) as f64 * scale).round() as i32).max(px(minimum));
        let margin = scaled(16, 6);
        let bottom = image.bottom.min(bottom);
        // Keep space for "240.0FPS/239.9FPS" even during warm-up or digit changes.
        const WIDTH_PER_HEIGHT: i32 = 7;
        let h = match self.config.fps_size {
            FpsSize::Large => scaled(54, 26),
            FpsSize::Medium => scaled(39, 21),
            FpsSize::Small => scaled(27, 17),
        }
        .min((width - 2 * margin) / WIDTH_PER_HEIGHT)
        .min(bottom - image.top - 2 * margin);
        if h <= 0 {
            return;
        }
        let w = h * WIDTH_PER_HEIGHT;
        let right = matches!(corner, FpsPosition::TopRight | FpsPosition::BottomRight);
        let lower = matches!(corner, FpsPosition::BottomLeft | FpsPosition::BottomRight);
        let x = if right { image.right - margin - w } else { image.left + margin };
        let last_y = bottom - h - margin;
        let mut y = if lower { last_y } else { image.top + margin };
        if lower {
            for &(id, left, row, width, _) in placed.iter() {
                if matches!(id, RECORD | REC_NOTE) && left < x + w && left + width > x && row < y + h {
                    y = (row - h - px(6)).max(image.top)
                }
            }
        } else {
            for &(id, left, row, width, height) in placed.iter() {
                if matches!(id, RATE_WARNING | PERFORMANCE_HINT | FULLSCREEN_HINT)
                    && left < x + w
                    && left + width > x
                    && row < y + h
                    && row + height > y
                {
                    y = (row + height + px(6)).min(last_y);
                }
            }
        }
        label(self.controls[FPS_OVERLAY], text);
        placed.push((FPS_OVERLAY, x, y, w, h));
    }

    pub(super) fn layout(&mut self) {
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(self.window, &mut client);
        }
        if client.right < 1 || client.bottom < 1 {
            return;
        }
        let native = unsafe { GetDpiForWindow(self.window) }.max(96) as i32;
        // A maximized window can be smaller than the tracking minimum on a
        // scaled display. Fit controls and their fonts to the same logical grid.
        let dpi = native.min(client.right * 96 / MIN_WIDTH).min(client.bottom * 96 / MIN_HEIGHT).max(72);
        if self.layout_dpi != dpi {
            self.controls.theme(self.config, dpi);
            self.layout_dpi = dpi;
        }
        self.arrange(client.right, client.bottom, dpi);
    }

    pub(super) fn arrange(&mut self, width: i32, height: i32, dpi: i32) {
        let c = &self.controls;
        let px = |n: i32| (n * dpi + 48) / 96;
        let lang = self.config.language;
        let full = self.fullscreen.is_some();
        let now = Instant::now();
        let escape = self.fullscreen.as_ref().is_some_and(|full| full.hint_until.is_some());
        let rates_visible = !self.previous_status.is_empty() && self.last.source.is_some();
        let limited = self.vfg_notice.limited();
        let warning = if limited { lang.text(Text::VfgSlow) } else { "" };
        c.warning_tip(warning);
        label(c[RATE_WARNING], warning);
        let show_marker = limited && (full || rates_visible);
        self.overlays.sync(self.window, self.vfg_notice.visible(), escape, show_marker, now);
        let marker = self.overlays.marker_visible();
        let file = self.file.is_some();
        let head = if full { 0 } else { px(56) };
        let rail = if full { width } else { width - px(92) };
        let panel_width = (width / 4).clamp(px(326), px(380));
        let split = if full { width } else { (rail - panel_width).max(1) };
        let mut placed = Vec::with_capacity(45);
        let mut put = |id, x, y, w, h| placed.push((id, x, y, w, h));
        let max_text = |id, keys: &[Text]| keys.iter().map(|key| measure(c[id], lang.text(*key))).max().unwrap_or(0);
        let mut top = 0;
        let mut bottom = height;
        let field_h = px(36);
        let step = field_h + px(6);
        let speed_width = px(62);
        let transport_width = 2 * step + speed_width;
        let transport = |x, y| {
            [
                (PLAY_PAUSE, x, y, field_h, field_h),
                (VIDEO_STOP, x + step, y, field_h, field_h),
                (SPEED, x + 2 * step, y, speed_width, field_h),
            ]
        };
        let rec_w = (max_text(RECORD, &[Text::StartRec, Text::RecSaving, Text::RecWorking])
            .max(measure(c[RECORD], "999:59:59"))
            + px(48))
        .min(px(208));
        let note = self.record_note();
        let note_w = if note.is_empty() { 0 } else { (measure(c[REC_NOTE], &note) + px(12)).min(px(210)) };
        if !full {
            let toolbar_y = (head - field_h) / 2;
            let brand_w = px(42) + measure(c[BRAND], "Halcyon-Vision") + px(2);
            put(BRAND, px(18), 0, brand_w, head - 1);
            let source_x = px(18) + brand_w + px(8);
            let toolbar_width = c.toolbar_width(dpi);
            let language_w = toolbar_width;
            if !combo_open(c[LANGUAGE])
                && self.placements.iter().find(|p| p.0 == LANGUAGE).is_none_or(|p| p.4 != field_h || p.3 != language_w)
            {
                let list_w =
                    Language::ALL.into_iter().map(|l| measure(c[LANGUAGE], l.self_name())).max().unwrap_or(0) + px(48);
                unsafe {
                    SendMessageW(c[LANGUAGE], CB_SETDROPPEDWIDTH, Some(WPARAM(list_w as usize)), None);
                }
            }
            let language_x = width - px(16) - language_w;
            put(LANGUAGE, language_x, toolbar_y, language_w, field_h);
            put(SETTINGS, language_x - px(8) - field_h, toolbar_y, field_h, field_h);
            if self.launch.simulation.is_none() {
                put(SOURCE, source_x, toolbar_y, toolbar_width, field_h);
            }

            top = head;
            if !self.previous_status.is_empty() {
                let status_h = px(36);
                // Reserve the marker even when hidden so an alert cannot resize
                // the viewport, reset presentation timing or move the numbers.
                let rates_w = measure(c[OUTPUT_RATES], "240.0 FPS   ·   1% Low 240.0") + px(30);
                let has_rates = self.last.source.is_some();
                let status_width = measure(c[STATUS], &self.previous_status) + px(58) + rates_w;
                let stacked = has_rates && status_width > split;
                let status_w = if has_rates && !stacked { split - rates_w - px(40) } else { split - px(30) };
                put(STATUS, px(15), head, status_w, status_h);
                top += status_h;
                if has_rates {
                    let y = if stacked { top } else { head };
                    let h = if stacked { px(24) } else { status_h };
                    let right = split - px(15);
                    let w = if marker {
                        let text_w = (measure(c[OUTPUT_RATES], &self.output_rates) + px(2)).min(rates_w - px(24));
                        put(RATE_WARNING, right - text_w - px(24), y + (h - px(20)) / 2, px(20), px(20));
                        text_w
                    } else {
                        rates_w
                    };
                    put(OUTPUT_RATES, right - w, y, w, h);
                    if stacked {
                        top += h;
                    }
                }
            }
            let fullscreen = max_text(FULLSCREEN, &[Text::Fullscreen]) + px(41);
            let toggle = max_text(PERFORMANCE, &[Text::Performance, Text::Collapse]) + px(42);
            let left = px(14);
            let stream_w = if self.stream.is_some() && !self.record.active() {
                max_text(STREAM_STOP, &[Text::StreamStop]) + px(46)
            } else {
                0
            };
            let note_w = note_w.min((split - 2 * left - rec_w - stream_w - px(16)).max(0));
            let action_width = if file {
                transport_width
            } else if self.recording_available() {
                rec_w + note_w + if stream_w > 0 { stream_w + px(6) } else { 0 }
            } else {
                0
            };
            let action_end = left + action_width;
            let full_x = split - left - fullscreen;
            let toggle_x = full_x - px(6) - toggle;

            // Anchor both buttons to the bottom right. Leave spare width between
            // the two control groups instead of stretching the meter tracks.
            let wrap_actions = action_end + px(6) > toggle_x;
            let gap_start = if wrap_actions { left } else { action_end + px(14) };
            let gap_end = toggle_x - px(14);
            let wrap_meters = self.meters_open && gap_end - gap_start < px(410);
            let centre = height - px(36);
            let button_y = centre - field_h / 2;
            let actions_y = if wrap_actions { button_y - px(49) } else { button_y };
            bottom = actions_y - px(18);
            if file {
                for (id, x, y, w, h) in transport(left, actions_y) {
                    put(id, x, y, w, h);
                }
            } else if self.recording_available() {
                put(RECORD, left, actions_y, rec_w, field_h);
                if stream_w > 0 {
                    put(STREAM_STOP, left + rec_w + px(6), actions_y, stream_w, field_h)
                }
                if note_w > 0 {
                    put(REC_NOTE, action_end - note_w, actions_y, note_w, field_h)
                }
            }
            if self.meters_open {
                let (start, end, y) = if wrap_meters {
                    bottom -= px(53);
                    (left, split - left, bottom + px(7))
                } else {
                    (gap_start, gap_end, centre - px(25))
                };
                let width = (end - start).min(px(MAX_METER_WIDTH));
                put(METERS, end - width, y, width, px(50));
            }
            put(PERFORMANCE, toggle_x, button_y, toggle, field_h);
            put(FULLSCREEN, full_x, button_y, fullscreen, field_h);

            let count = surface::TABS.len() as i32;
            let tab_gap = if height < px(545) { px(4) } else { px(8) };
            let tab_top = if height < px(545) { px(8) } else { px(12) };
            let tab_h = ((height - head - 2 * tab_top - (count - 1) * tab_gap) / count).min(px(72));
            for (i, page) in surface::NAV_ORDER.into_iter().enumerate() {
                put(
                    surface::tab_id(page),
                    rail + px(8),
                    head + tab_top + i as i32 * (tab_h + tab_gap),
                    width - rail - 2 * px(8),
                    tab_h,
                );
            }
            // Below 100% scale, rounded font sizes can outgrow the panel margins.
            let inset = px(if dpi < 96 { 14 } else { 18 });
            let x = split + inset;
            let w = rail - split - 2 * inset;
            let short = height < px(590);
            let dense_image = self.page == IMAGE_PAGE
                && height < px(if self.config.white_balance == WhiteBalance::Smart { 710 } else { 650 })
                && self.can_hdr()
                && self.config.video.hdr
                && self.config.video.upscaler != Upscaler::Off;
            let title_h = px(if dense_image {
                30
            } else if short {
                45
            } else {
                60
            });
            // Omit the redundant title before shrinking interactive controls.
            let compact = height < px(560)
                && ((dense_image && self.config.white_balance == WhiteBalance::Smart)
                    || self.page == 1
                    || (self.page == 0 && self.source == Source::Card));
            let mut y = head + px(1);
            if !compact {
                put(HEADING, x, head, w, title_h);
                put(DIVIDER, x, head + title_h, w, px(1));
                y = head
                    + title_h
                    + px(if dense_image {
                        4
                    } else if short {
                        8
                    } else {
                        16
                    });
            }
            let space = height - y - px(10);
            let line = px(20);
            let label_h = line + if short { 0 } else { px(4) };
            let row = label_h + field_h;
            let gutter = px(8);
            let field = |p: &mut Vec<Placement>, id, x, y, w| {
                p.push((CAPTION + id, x, y, w, line));
                p.push((id, x, y + label_h, w, field_h));
            };
            match self.page {
                DASH_PAGE => put(DASH_BODY, x, y, w, space),
                0 if self.source == Source::Choose => put(SOURCE_NOTE, x, y, w, line),
                0 if self.source == Source::Video => {
                    let gap = px(12);
                    put(FILE_OPEN, x, y, w, field_h);
                    y += field_h + gap;
                    let half = (w - gutter) / 2;
                    put(FILE_TOGGLE, x, y, half, field_h);
                    put(FILE_CLOSE, x + w - half, y, half, field_h);
                    y += field_h + gap;
                    field(&mut placed, AUDIO_TRACK, x, y, w);
                }
                0 if self.source == Source::PlayStation => {
                    let paired = self.remote.keys.is_some();
                    let gap =
                        if paired { ((space - 5 * row - field_h - px(44)) / 6).clamp(px(2), px(14)) } else { px(12) };
                    let half = (w - gutter) / 2;
                    let right = x + w - half;
                    let console_w = px(100);
                    field(&mut placed, CONSOLE, x, y, console_w);
                    field(&mut placed, HOST, x + console_w + gutter, y, w - console_w - gutter);
                    y += row + gap;
                    if paired {
                        for (a, b) in [(STREAM_SIZE, STREAM_FPS), (BITRATE, CODEC)] {
                            field(&mut placed, a, x, y, half);
                            field(&mut placed, b, right, y, half);
                            y += row + gap;
                        }
                        for id in [PAD, PASSCODE] {
                            field(&mut placed, id, x, y, w);
                            y += row + gap;
                        }
                        placed.push((UNPAIR, x, y, half, field_h));
                        placed.push((STREAM, right, y, half, field_h));
                    } else {
                        for id in [PAIR_ID, PAIR_PIN] {
                            field(&mut placed, id, x, y, w);
                            y += row + gap;
                        }
                        placed.push((IMPORT, x, y, half, field_h));
                        placed.push((PAIR, right, y, half, field_h));
                    }
                    y += field_h + gap;
                    placed.push((SOURCE_NOTE, x, y, w, height - y - px(6)));
                }
                0 => {
                    let refresh = max_text(REFRESH, &[Text::Refresh]) + px(42);
                    let refresh_h = if short { px(28) } else { field_h };
                    let first = refresh_h + px(4) + field_h;
                    let gap = ((space - first - 4 * row - 2 * field_h - label_h) / 6).min(px(16));
                    put(CAPTION + INPUT, x, y, w - refresh - gutter, refresh_h);
                    put(REFRESH, x + w - refresh, y, refresh, refresh_h);
                    put(INPUT, x, y + first - field_h, w, field_h);
                    y += first + gap;
                    for id in [RESOLUTION, RATE, FORMAT, AUDIO] {
                        field(&mut placed, id, x, y, w);
                        y += row + gap;
                    }
                    let half = (w - gutter) / 2;
                    placed.push((CAPTURE_CANCEL, x, y, half, field_h));
                    placed.push((CAPTURE_APPLY, x + w - half, y, half, field_h));
                    y += field_h + gap;
                    placed.push((START, x, y, w, field_h));
                    placed.push((HINT, x, y + field_h + label_h - line, w, line));
                }
                1 => {
                    let gap = ((space - 2 * field_h - 5 * row - line) / 7).clamp(0, px(16));
                    put(GENERATION, x, y, w, field_h);
                    y += field_h + gap;
                    field(&mut placed, BACKEND, x, y, w);
                    y += row + gap;
                    let half = (w - gutter) / 2;
                    field(&mut placed, MULTIPLIER, x, y, half);
                    field(&mut placed, QUALITY, x + w - half, y, half);
                    y += row + gap;
                    placed.push((VFG_PERFORMANCE, x, y, w, field_h));
                    y += field_h + gap;
                    field(&mut placed, MOTION, x, y, w);
                    y += row + gap;
                    field(&mut placed, DEDUP, x, y, w);
                    y += row + gap;
                    field(&mut placed, FPS_POSITION, x, y, half);
                    field(&mut placed, FPS_SIZE, x + w - half, y, half);
                    placed.push((HINT, x, y + row + gap, w, line));
                }
                HUD_PAGE => {
                    put(HUD_ALL, x, y, w, field_h);
                    y += field_h + px(12);
                    put(SECTION_RULE, x, y, w, px(1));
                    y += px(13);
                    for id in HUD_OPTIONS {
                        put(id, x, y, w, field_h);
                        y += field_h + px(12);
                    }
                    put(HINT, x, y, w, line);
                }
                FLOW_PAGE => {
                    let gap = ((space - 3 * row - field_h - line) / 4).min(px(16));
                    for id in [FLOW, FLOW_PRESET, FLOW_SCALE] {
                        field(&mut placed, id, x, y, w);
                        y += row + gap;
                    }
                    placed.push((FLOW_OVERLAY, x, y, w, field_h));
                    placed.push((HINT, x, y + field_h + gap, w, line));
                }
                NR_PAGE => {
                    let hint_h = if unsafe { GetWindowTextLengthW(c[HINT]) } > 0 { 2 * line } else { 0 };
                    let room = space - hint_h;
                    let stacked_choices = room >= px(580);
                    let stacked_sliders = room >= px(500);
                    let choice_h = if stacked_choices { row } else { field_h };
                    let button_h = if room < px(390) { px(28) } else { field_h };
                    let number_h = px(if room < px(365) { 22 } else { 26 });
                    let slider_h = if stacked_sliders { number_h + px(18) } else { number_h };
                    let spare = room - 3 * button_h - field_h - 3 * choice_h - 4 * slider_h;
                    let captions = (spare / label_h).clamp(0, 2);
                    let gap = ((spare - captions * label_h) / 11).clamp(0, px(12));
                    placed.push((NR_ENABLE, x, y, w, button_h));
                    y += button_h + gap;
                    if captions >= 1 {
                        placed.push((CAPTION + NR, x, y, w, line));
                        y += label_h;
                    }
                    placed.push((NR, x, y, w, field_h));
                    y += field_h + gap;
                    if captions == 2 {
                        placed.push((CAPTION + NR_PRESET_A, x, y, w, line));
                        y += label_h;
                    }
                    let half = (w - gutter) / 2;
                    placed.push((NR_PRESET_A, x, y, half, button_h));
                    placed.push((NR_PRESET_B, x + half + gutter, y, w - half - gutter, button_h));
                    y += button_h + gap;
                    for (id, key) in [(NR_MOTION, Text::NrMotion), (NR_SCALE, Text::NrScale), (NR_STYLE, Text::NrStyle)]
                    {
                        if stacked_choices {
                            field(&mut placed, id, x, y, w);
                        } else {
                            let caption = (measure(c[CAPTION + id], lang.text(key)) + px(5)).max(w * 2 / 5);
                            placed.push((CAPTION + id, x, y, caption, field_h));
                            placed.push((id, x + caption + gutter, y, w - caption - gutter, field_h));
                        }
                        y += choice_h + gap;
                    }
                    let number_w = px(48);
                    for (key, id, _) in NR_FIELDS {
                        if id == NR_SKIN {
                            placed.push((NR_MASK, x, y, w, button_h));
                            y += button_h + gap;
                        }
                        placed.push((id + 1, x + w - number_w, y, number_w, number_h));
                        if stacked_sliders {
                            placed.push((CAPTION + id, x, y, w - number_w - gutter, number_h));
                            placed.push((id, x, y + number_h, w, slider_h - number_h));
                        } else {
                            let caption = measure(c[CAPTION + id], lang.text(key)) + px(5);
                            placed.push((CAPTION + id, x, y, caption, number_h));
                            placed.push((id, x + caption, y, w - caption - number_w - gutter, number_h));
                        }
                        y += slider_h + gap;
                    }
                    if hint_h > 0 {
                        placed.push((HINT, x, y, w, hint_h));
                    }
                }
                IMAGE_PAGE => {
                    put(CAPTION + UPSCALER, x, y, w, line);
                    put(UPSCALER, x, y + label_h, w, field_h);
                    y += row;
                    let video = self.config.for_signal(self.native_hdr()).video;
                    if matches!(video.upscaler, Upscaler::Fsr1 | Upscaler::Nis) {
                        let (key, id, _) = SHARP_FIELDS[usize::from(video.upscaler == Upscaler::Fsr1)];
                        let number = px(60);
                        let caption = measure(c[CAPTION + id], lang.text(key)) + px(6);
                        y += px(if dense_image { 2 } else { 8 });
                        if dense_image && caption + number + gutter + px(65) < w {
                            put(CAPTION + id, x, y, caption, px(26));
                            put(id, x + caption, y, w - caption - number - gutter, px(26));
                        } else {
                            put(CAPTION + id, x, y, w - number - gutter, px(26));
                            put(id, x, y + px(26), w, px(20));
                        }
                        put(id + 1, x + w - number, y, number, px(26));
                        y += if dense_image && caption + number + gutter + px(65) < w { px(26) } else { px(46) };
                    }
                    let ngu = video.upscaler == Upscaler::Ngu;
                    if ngu {
                        let space = px(if dense_image {
                            1
                        } else if short {
                            4
                        } else {
                            8
                        });
                        let import_w = max_text(NGU_IMPORT, &[Text::ImportNgu]) + px(42);
                        let import_h = px(if dense_image {
                            24
                        } else if short {
                            28
                        } else {
                            32
                        });
                        y += space;
                        put(NGU_STATUS, x, y, w - import_w - gutter, import_h);
                        put(NGU_IMPORT, x + w - import_w, y, import_w, import_h);
                        y += import_h + space;
                        let half = (w - gutter) / 2;
                        for (id, left) in [(NGU_MODE, x), (NGU_QUALITY, x + w - half)] {
                            put(CAPTION + id, left, y, half, line);
                            put(id, left, y + label_h, half, field_h);
                        }
                        y += row + space;
                        put(CAPTION + NGU_PRECISION, x, y, half, field_h);
                        put(NGU_PRECISION, x + w - half, y, half, field_h);
                        y += field_h;
                    }
                    if self.vsr_available && video.upscaler == Upscaler::Vsr {
                        let spacing = px(if dense_image {
                            2
                        } else if short {
                            6
                        } else {
                            12
                        });
                        y += spacing;
                        put(CAPTION + VSR_STANDARD, x, y, w, line);
                        y += label_h;
                        let half = (w - gutter) / 2;
                        put(VSR_STANDARD, x, y, half, field_h);
                        put(VSR_HIGH_BITRATE, x + half + gutter, y, w - half - gutter, field_h);
                        y += field_h + spacing;
                        put(CAPTION + LEVEL, x, y, w, line);
                        y += label_h;
                        let gap = px(4);
                        let buttons_w = w - 3 * gap;
                        for i in 0..4 {
                            let left = i * buttons_w / 4;
                            let right = (i + 1) * buttons_w / 4;
                            put(LEVEL + i as usize, x + left + i * gap, y, right - left, field_h);
                        }
                        y += field_h;
                    }
                    let pad = px(if dense_image {
                        1
                    } else if short {
                        6
                    } else if ngu {
                        10
                    } else {
                        15
                    });
                    y += pad;
                    put(CAPTION + WHITE_BALANCE, x, y, w, line);
                    put(WHITE_BALANCE, x, y + label_h, w, field_h);
                    y += row;
                    if self.config.white_balance == WhiteBalance::Smart {
                        let gap = px(if dense_image { 2 } else { 6 });
                        let strength = (w - gutter) * 2 / 5;
                        put(BALANCE_STRENGTH, x, y + gap, strength, field_h);
                        put(BALANCE_VIEW, x + strength + gutter, y + gap, w - strength - gutter, field_h);
                        y += field_h + gap;
                    }
                    put(SECTION_RULE, x, y + pad, w, px(1));
                    y += 2 * pad + px(1);
                    if self.can_hdr() && video.hdr {
                        let auto_w = max_text(AUTO_PEAK, &[Text::PeakFallback, Text::AutoPeak]) + px(16);
                        put(HDR, x, y, w - auto_w - gutter, field_h);
                        put(AUTO_PEAK, x + w - auto_w, y, auto_w, field_h);
                    } else {
                        put(HDR, x, y, w, field_h);
                    }
                    y += field_h + if dense_image { px(1) } else { gutter };
                    if self.can_hdr() && video.hdr {
                        let number = px(56);
                        let bottom_pad = px(if compact {
                            1
                        } else if dense_image {
                            4
                        } else {
                            10
                        });
                        let step = ((height - bottom_pad - y - line) / 4).min(px(66));
                        for (key, id, _) in FIELDS {
                            put(id + 1, x + w - number, y, number, px(26));
                            if step < px(26) + px(18) {
                                let caption = measure(c[CAPTION + id], lang.text(key)) + px(5);
                                put(CAPTION + id, x, y, caption, px(26));
                                put(id, x + caption, y, w - caption - number - gutter, px(26));
                            } else {
                                put(CAPTION + id, x, y, w - number - gutter, px(26));
                                put(id, x, y + px(26), w, px(18));
                            }
                            y += step;
                        }
                    }
                    put(HINT, x, y, w, line);
                }
                _ => {
                    let gap = px(4);
                    let pad = ((space - 2 * label_h - 4 * field_h - gap - row) / 4).clamp(0, px(16));
                    put(CAPTION + BALANCED, x, y, w, line);
                    y += label_h;
                    put(BALANCED, x, y, w, field_h);
                    y += field_h + pad;
                    put(SECTION_RULE, x, y, w, px(1));
                    y += px(1) + pad;
                    put(CAPTION + SYNC_SECTION, x, y, w, line);
                    y += label_h;
                    for id in [VSYNC, VRR] {
                        put(id, x, y, w, field_h);
                        y += field_h + gap;
                    }
                    y += pad - gap;
                    put(REFLEX_RULE, x, y, w, px(1));
                    y += px(1) + pad;
                    put(REFLEX, x, y, w, field_h);
                    put(HINT, x, y + row - line, w, line);
                }
            }
        }
        if full && marker {
            placed.push((RATE_WARNING, width - px(40), px(16), px(24), px(24)));
        } else if marker
            && !rates_visible
            && let Some(&last) = self.placements.iter().find(|p| p.0 == RATE_WARNING)
        {
            // A stopped or disconnected source can remove the strip mid-fade.
            placed.push(last);
        }
        let mut hint_y = top + px(20);
        for (id, key) in self.overlays.rows() {
            c.check(id, key == Text::VfgSlow);
            let hint = lang.text(key);
            label(c[id], hint);
            let available = if full && marker { (width - px(96)).max(1) } else { width };
            let longest = hint.lines().map(|line| measure(c[id], line)).max().unwrap_or(0);
            let hint_width = (longest + px(36)).min(available);
            let hint_height = px(14 + 24 * (hint.lines().count() as i32).max(1));
            placed.push((id, (width - hint_width) / 2, hint_y, hint_width, hint_height));
            hint_y += hint_height + px(8);
        }
        if file && (self.scrubbing || self.fullscreen.as_ref().is_none_or(|full| !full.cursor_hidden)) {
            let seek_h = px(if full { 50 } else { 33 });
            bottom -= seek_h;
            let time_width = measure(c[TIME], "999:59:59 / 999:59:59") + px(8);
            let left = if full {
                placed.extend(transport(px(12), bottom + px(7)));
                transport_width + px(23)
            } else {
                px(13)
            };
            let time_left = split - px(16) - time_width;
            placed.push((TIMELINE, left, bottom, time_left - left - px(9), seek_h));
            placed.push((TIME, time_left, bottom, time_width, seek_h));
        }
        if self.recording_available() && self.fullscreen.as_ref().is_some_and(|f| !f.cursor_hidden) {
            let y = height - field_h - px(12);
            placed.push((RECORD, px(12), y, rec_w, field_h));
            if note_w > 0 {
                placed.push((REC_NOTE, px(18) + rec_w, y, note_w, field_h))
            }
        }
        let video_height = (bottom - top).max(1);
        // Fit the image once for both the swap chain and its overlay. In
        // fullscreen the transport clips the image without resizing it.
        let (sw, sh) = self.last.source.map_or((16, 9), |format| (format.width, format.height));
        let fit_height = if full { height } else { video_height };
        let scale = (f64::from(split) / f64::from(sw)).min(f64::from(fit_height) / f64::from(sh));
        let fw = (f64::from(sw) * scale).round().max(1.) as i32;
        let fh = (f64::from(sh) * scale).round().max(1.) as i32;
        let left = (split - fw) / 2;
        let image_top = top + (fit_height - fh) / 2;
        let image = RECT { left, top: image_top, right: left + fw, bottom: image_top + fh };
        self.place_fps(image, bottom, dpi, &mut placed);
        let idle = self.worker.is_none() && !file;
        // The idle prompt is themed. Only a visible viewport needs a dark backing.
        c.chrome(head, split, rail, top, top + video_height, idle);
        if idle && self.launch.simulation.is_none() {
            let gap = if split < px(520) { px(5) } else { px(14) };
            let cw = ((split - 4 * gap) / 3).min(px(176));
            // Let a long Capture Card label borrow equal space from its neighbors.
            let capture_width = measure(c[PICK_CARD], lang.text(Text::Card)) + px(12);
            let side = ((3 * cw - capture_width) / 2).min(cw).max(1);
            let ch = (video_height - px(70)).clamp(px(86), px(130)).min(cw);
            let mut x = (split - (cw * 3 + 2 * gap)) / 2;
            let y = top + (video_height - ch + px(50)) / 2;
            placed.push((PROMPT, 0, y - px(54), split, px(34)));
            for (id, width) in PICKS.into_iter().zip([side, 3 * cw - 2 * side, side]) {
                placed.push((id, x, y, width, ch));
                x += width + gap;
            }
        } else if idle {
            placed.push((EMPTY, 0, top, split, video_height));
        }
        place_controls(c, &self.placements, &placed, dpi);
        self.placements = placed;
        self.overlays.present(c, now);
        if self.placements.iter().any(|p| p.0 == FPS_OVERLAY) {
            c.overlay(FPS_OVERLAY, 255);
        }
        let bounds = Some((top, split, video_height));
        if self.video_bounds != bounds {
            position(c.video_area, 0, top, split, video_height);
        }
        if self.video_bounds != bounds || self.frame_size != (fw, fh) {
            position(c.video, image.left, image.top - top, fw, fh);
        }
        self.video_bounds = bounds;
        show(c.video_area, !idle);
        let view = Viewport { width: fw as u32, height: fh as u32, fullscreen: full };
        if let Some(worker) = &self.worker
            && self.render_view != Some(view)
        {
            worker.send(Command::Resize(view));
        }
        self.frame_size = (fw, fh);
        self.render_view = Some(view);
    }
}
