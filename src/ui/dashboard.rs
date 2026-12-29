use super::*;
use crate::{
    gpu::{HDR, ReflexState},
    statistics::{FRAME_LOW_WINDOW, PACING_WINDOW, Stage},
};
use meters::HardwareSample;
use std::collections::VecDeque;

pub(super) const POINTS: usize = 31;
const MISSING: &str = "—";

// Fixed one-second buckets keep all traces on the same 30-second time axis.
// Missing buckets break the line, including while the monitor was hidden.
pub(super) struct Trend<const N: usize> {
    origin: Instant,
    points: VecDeque<(u64, Instant, [f32; N])>,
}
impl<const N: usize> Default for Trend<N> {
    fn default() -> Self {
        Self { origin: Instant::now(), points: VecDeque::new() }
    }
}
impl<const N: usize> Trend<N> {
    pub fn push(&mut self, now: Instant, values: [f32; N]) {
        let bucket = now.saturating_duration_since(self.origin).as_secs();
        if let Some((last, at, old)) = self.points.back_mut()
            && *last == bucket
        {
            *at = now;
            *old = values;
            return;
        }
        self.points.push_back((bucket, now, values));
        while self.points.front().is_some_and(|(at, _, _)| bucket - at >= POINTS as u64) {
            self.points.pop_front();
        }
    }

    pub fn lines(&self, now: Instant) -> [[f32; POINTS]; N] {
        let bucket = now.saturating_duration_since(self.origin).as_secs();
        let mut lines = [[-1.; POINTS]; N];
        let mut previous: Option<(usize, Instant, [f32; N])> = None;
        for &(at, sampled, point) in &self.points {
            let age = bucket.saturating_sub(at) as usize;
            if age < POINTS {
                let x = POINTS - 1 - age;
                // Normal timer jitter can put readings one second apart into
                // buckets two columns apart. Draw the segment between those readings.
                if let Some((prior, stamp, values)) = previous
                    && x == prior + 2
                    && sampled.duration_since(stamp) < Duration::from_millis(1500)
                {
                    for i in 0..N {
                        if values[i] >= 0. && point[i] >= 0. {
                            lines[i][x - 1] = (values[i] + point[i]) * 0.5;
                        }
                    }
                }
                for (line, value) in lines.iter_mut().zip(point) {
                    line[x] = value;
                }
                previous = Some((x, sampled, point));
            }
        }
        lines
    }
}

#[derive(Default)]
pub(super) struct DashboardView {
    output: Trend<2>,
    source: Option<(u64, bool)>,
    pub(super) drawn: Option<Instant>,
}

impl DashboardView {
    pub fn reset_output(&mut self) {
        *self = Self::default();
    }

    pub fn observe_output(&mut self, now: Instant, epoch: u64, fps: Option<f64>, low: Option<f64>, estimated: bool) {
        if let Some(fps) = fps {
            if self.source.is_some_and(|previous| previous != (epoch, estimated)) {
                let bucket = now.saturating_duration_since(self.output.origin).as_secs();
                if let Some((_, _, point)) = self.output.points.iter_mut().rev().find(|(at, _, _)| *at < bucket) {
                    *point = [-1.; 2];
                }
            }
            self.source = Some((epoch, estimated));
            self.output.push(now, [fps as f32, low.map_or(-1., |v| v as f32)]);
        } else if self.source.is_some() {
            self.output.push(now, [-1.; 2]);
        }
    }
}

// Keep the row tags and layout in sync with native/dashboard_ui.inl.
// A negative fraction is a missing reading, distinct from a measured zero.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Kind {
    Section,
    Row,
    Total,
    Subheading,
    Timing,
    Ring,
    Fps,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Badge {
    None,
    On,
    Off,
    Warning,
}
struct Row {
    kind: Kind,
    badge: Badge,
    fraction: f32,
    label: Vec<u16>,
    value: Vec<u16>,
    extra: Vec<u16>,
}
#[repr(C)]
struct NativeRow {
    kind: Kind,
    badge: Badge,
    fraction: f32,
    label: *const u16,
    value: *const u16,
    extra: *const u16,
}
unsafe extern "C" {
    fn hal_ui_dashboard(window: HWND, rows: *const NativeRow, count: usize, curves: *const f32);
}

struct Cards {
    rows: Vec<Row>,
    lang: Language,
}

impl Cards {
    fn add(&mut self, kind: Kind, label: &str, value: &str, extra: &str, fraction: f32) -> &mut Row {
        self.rows.push(Row {
            kind,
            badge: Badge::None,
            fraction,
            label: wide(label),
            value: wide(value),
            extra: wide(extra),
        });
        self.rows.last_mut().unwrap()
    }

    fn section(&mut self, key: Text, value: &str) {
        self.add(Kind::Section, self.lang.text(key), value, "", -1.);
    }

    fn row(&mut self, key: Text, value: &str) -> &mut Row {
        self.add(Kind::Row, self.lang.text(key), value, "", -1.)
    }

    fn status(&mut self, kind: Kind, name: &str, state: Text) {
        self.add(kind, name, self.lang.text(state), "", -1.).badge = match state {
            Text::On => Badge::On,
            Text::Off => Badge::Off,
            _ => Badge::Warning,
        };
    }

    fn count(&self, n: u64) -> String {
        match self.lang {
            Language::Hans | Language::Hant => format!("{n} 次"),
            _ => n.to_string(),
        }
    }

    fn output(&mut self, s: &Snapshot, connected: bool, playing: bool) {
        let lang = self.lang;
        let [w, h] = s.output_size;
        let caption = if connected && w > 0 && h > 0 { format!("{w} × {h}") } else { "30 s".into() };
        self.section(Text::FramePacing, &caption);
        let (fps, low, estimated) = s.ui_output(playing);
        let output = fps.map_or_else(|| MISSING.into(), |v| lang.fps(v));
        let low = low.map_or_else(|| MISSING.into(), |v| lang.fps(v));
        self.add(Kind::Fps, lang.text(Text::FrameRate), &output, &low, -1.);

        let details = if playing && !estimated { s.live_pacing } else { Default::default() };
        for (key, window, reading) in [
            (Text::FrameLow, FRAME_LOW_WINDOW, details.frame_low.map(|n| format!("{} FPS", lang.fps(n)))),
            (Text::LongestInterval, PACING_WINDOW, details.longest_ms.map(|n| format!("{} ms", lang.decimal(n)))),
            (Text::Stutters, PACING_WINDOW, details.stutters.map(|n| self.count(n.into()))),
        ] {
            let label = format!("{} · {} s", lang.text(key), window.as_secs());
            self.add(Kind::Row, &label, reading.as_deref().unwrap_or(MISSING), "", -1.);
        }
    }

    fn fallbacks(&mut self, log: &crate::fallbacks::FallbackLog) {
        self.section(Text::Fallbacks, "≥ 5 s");
        if log.entries().next().is_none() {
            self.row(Text::NoFallbacks, "");
        }
        for (reason, n) in log.entries() {
            let value = self.count(n);
            self.add(Kind::Row, reason.label(self.lang), &value, "", -1.).badge = Badge::Warning;
        }
    }

    fn resources(&mut self, hardware: HardwareSample) {
        self.section(Text::Resources, "");
        let memory = |used: u64, total: u64| if total == 0 { -1. } else { used as f32 / total as f32 };
        for (label, fraction) in [
            ("CPU", hardware.cpu / 100.),
            ("GPU", hardware.gpu / 100.),
            (self.lang.text(Text::SystemMemory), memory(hardware.ram_used, hardware.ram_total)),
            (self.lang.text(Text::DedicatedMemory), memory(hardware.vram_used, hardware.vram_total)),
        ] {
            let valid = fraction.is_finite() && fraction >= 0.;
            let ratio = if valid { fraction.min(1.) } else { -1. };
            let value = if valid { format!("{:.0}%", ratio * 100.) } else { MISSING.into() };
            self.add(Kind::Ring, label, &value, "", ratio);
        }
    }

    fn latency(&mut self, s: &Snapshot, cfg: Settings, playing: bool, file: bool) {
        let lang = self.lang;
        let t = |key| lang.text(key);
        let mut readings = Vec::with_capacity(16);
        let stage = |id: Stage| s.stages[id as usize].map(|pair| pair[0]);
        let xess = cfg.active_backend() == Some(Backend::Xess);
        let dedup = s.source.map_or(cfg.dedup, |f| cfg.dedup.for_rate(f.rate));
        // The totals include the processing passes. Their scale is usually
        // tens of milliseconds while individual operations can take microseconds.
        readings.push((t(Text::SubmissionLatency), s.live_ms.submit));
        if !xess {
            readings.push((t(Text::DisplayEstimate), s.live_ms.display));
        }
        self.timers(Text::LatencyDetails, &readings, playing);
        readings.clear();
        if !file {
            readings.push((t(Text::Copy), stage(Stage::Copy)));
        }
        if !file && dedup != DedupMode::Off {
            readings.push((t(Text::Deduplicate), stage(Stage::Dedup)));
        }
        readings.push((t(Text::Queue), stage(Stage::Queue)));
        readings.push((t(Text::Upload), stage(Stage::Upload)));
        if cfg.white_balance != WhiteBalance::Off {
            readings.push((t(Text::BalanceAnalysis), stage(Stage::BalanceAnalysis)));
        }
        if cfg.needs_flow(cfg.neural_rendering, true) {
            readings.push((t(Text::OpticalFlow), stage(Stage::Flow)));
        }
        if cfg.neural_rendering {
            readings.push(("NR", stage(Stage::NeuralRendering)));
        }
        match cfg.video.upscaler {
            Upscaler::Off => {}
            Upscaler::Vsr => readings.push((t(Text::RtxVsr), stage(Stage::VideoVsr))),
            _ => readings.push((cfg.video.upscaler.label(lang), stage(Stage::VideoSpatial))),
        }
        if cfg.video.hdr {
            readings.push((t(Text::RtxHdr), stage(Stage::VideoHdr)));
        }
        if xess {
            readings.push((t(Text::XellWait), stage(Stage::XellWait)));
            readings.push((t(Text::XessPresent), stage(Stage::XessPresent)));
        } else {
            if cfg.generation_enabled {
                readings.push((cfg.backend.label(), stage(Stage::Generation)));
            }
            if cfg.reflex.enabled() || (playing && s.reflex.details.driver_enabled == 1) {
                readings.push((t(Text::ReflexWait), s.reflex.sleep_ms.map(|v| v[0])));
            }
            readings.push((t(Text::SyncPresent), stage(Stage::SyncPresent)));
        }

        self.timers(Text::ProcessingTime, &readings, playing);
    }

    fn timers(&mut self, title: Text, readings: &[(&str, Option<f64>)], playing: bool) {
        let valid = |v: &f64| playing && v.is_finite() && *v >= 0.;
        let peak = readings.iter().filter_map(|(_, v)| v.filter(valid)).fold(0., f64::max);
        // Use 1, 2, 5, 10, 20, 50… ms so small variations keep the same scale.
        let mut base = 1.;
        while 10. * base < peak {
            base *= 10.;
        }
        let scale = [1., 2., 5., 10.].map(|step| step * base).into_iter().find(|&v| v >= peak).unwrap_or(10. * base);
        let range = if peak > 0. { format!("0–{scale:.0} ms") } else { String::new() };
        let kind = if title == Text::LatencyDetails {
            let mut caption = String::from("P50 · 2 s");
            if !range.is_empty() {
                caption += " · ";
                caption += &range;
            }
            self.section(title, &caption);
            Kind::Total
        } else {
            self.add(Kind::Subheading, self.lang.text(title), &range, "", -1.);
            Kind::Timing
        };
        for &(label, value) in readings {
            if let Some(ms) = value.filter(valid) {
                let value = if ms > 0. && ms < 0.005 {
                    format!("<{}", self.lang.decimal(0.01))
                } else if ms >= 1000. {
                    format!("{ms:.0}")
                } else {
                    self.lang.decimal(ms)
                };
                self.add(kind, label, &format!("{value} ms"), "", (ms / scale) as f32);
            } else {
                self.add(kind, label, MISSING, "", -1.);
            }
        }
    }
}

fn state(enabled: bool, connected: bool, active: bool, failed: bool) -> Text {
    if !enabled {
        Text::Off
    } else if connected && failed {
        Text::Unavailable
    } else if connected && !active {
        Text::Inactive
    } else {
        Text::On
    }
}

impl App {
    pub(super) fn dashboard_visible(&self) -> bool {
        self.page == DASH_PAGE && self.fullscreen.is_none()
    }

    pub(super) fn sync_dashboard(&self) {
        self.dashboard.borrow_mut().drawn = None;
        if let Some(worker) = &self.worker {
            worker.send(Command::Dashboard(self.dashboard_visible()));
        }
    }

    pub(super) fn draw_dashboard(&self, now: Instant, hardware: HardwareSample) {
        let mut view = self.dashboard.borrow_mut();
        if view.drawn.is_some_and(|at| now.duration_since(at) < Duration::from_millis(250)) {
            return;
        }
        view.drawn = Some(now);
        let curves = view.output.lines(now);
        let lang = self.config.language;
        let s = &self.last;
        let file = self.file.as_ref().map(file_playback::Playback::status);
        let connected = self.worker.is_some() && s.signal == Signal::Live;
        let playing = connected && file.as_ref().is_none_or(|v| v.phase == Phase::Playing);
        let mut cards = Cards { rows: Vec::with_capacity(48), lang };
        cards.output(s, connected, playing && !self.scrubbing);
        cards.fallbacks(&self.vfg_notice.history);
        cards.resources(hardware);

        let cfg = s
            .applied_settings
            .filter(|_| connected)
            .unwrap_or_else(|| self.worker_settings())
            .for_signal(self.native_hdr());
        cards.latency(s, cfg, playing, file.is_some());
        self.input_card(&mut cards, file.as_ref(), connected);
        self.frame_card(&mut cards, cfg, connected, playing);
        self.flow_card(&mut cards, cfg, connected);
        self.image_card(&mut cards, cfg, connected);
        self.sync_card(&mut cards, cfg, connected);
        self.nr_card(&mut cards, cfg, connected);

        let rows: Vec<_> = cards
            .rows
            .iter()
            .map(|row| NativeRow {
                kind: row.kind,
                badge: row.badge,
                fraction: row.fraction,
                label: row.label.as_ptr(),
                value: row.value.as_ptr(),
                extra: row.extra.as_ptr(),
            })
            .collect();
        unsafe {
            hal_ui_dashboard(self.controls[DASH_BODY], rows.as_ptr(), rows.len(), curves.as_flattened().as_ptr());
        }
    }

    fn input_card(&self, c: &mut Cards, file: Option<&file_playback::Status>, connected: bool) {
        let lang = c.lang;
        let t = |key| lang.text(key);
        c.section(Text::Input, "");
        let source = if self.source == Source::PlayStation {
            t(Text::LocalPlay)
        } else if self.source == Source::Choose {
            MISSING
        } else if file.is_some() || self.source == Source::Video {
            if self.file_name.is_empty() { t(Text::VideoFile) } else { &self.file_name }
        } else if self.launch.simulation.is_some() {
            t(Text::Simulated)
        } else {
            self.input().map_or(MISSING, |device| &device.name)
        };
        c.row(Text::SignalSource, source);
        let prefs = self
            .device_id()
            .filter(|_| file.is_none() && self.source == Source::Card)
            .map(|id| self.capture_preferences.get(id));
        let live = self.last.source.filter(|_| connected || file.is_some());
        let mode = live.map(crate::capture_settings::CaptureRequest::from).or_else(|| prefs.as_ref().map(|p| p.mode));
        let transfer = file.and_then(|f| f.source_hdr).or_else(|| {
            live.map(|f| f.transfer).or_else(|| prefs.as_ref().and_then(|p| p.transfer)).map(|tr| match tr {
                Transfer::Pq => "HDR10",
                Transfer::Hlg => "HLG",
                Transfer::Sdr => "SDR",
            })
        });
        let format = mode.filter(|m| *m != Default::default()).map(|m| {
            let auto = t(Text::Auto);
            let size = m.resolution.map_or_else(|| auto.to_owned(), |(w, h)| format!("{w}×{h}"));
            let pixel = m.pixel.map_or(auto, |p| p.label());
            let rate = m.rate.map_or_else(|| auto.to_owned(), |r| self.source_rate(r));
            format!("{size} · {pixel} · {rate}")
        });
        let fallback = if prefs.is_some() { t(Text::Auto) } else { MISSING };
        c.row(Text::CaptureFormat, format.as_deref().unwrap_or(fallback));
        c.row(Text::DynamicRange, transfer.unwrap_or(fallback));
        let audio = if self.stream.is_some() {
            "Opus · 48 kHz"
        } else if let Some(file) = file {
            file.tracks.format().unwrap_or(match file.phase {
                Phase::Opening | Phase::Failed(_) => MISSING,
                _ => t(Text::NoAudio),
            })
        } else if let Some(prefs) = prefs {
            match prefs.audio {
                AudioChoice::Off => return c.status(Kind::Row, t(Text::AudioFormat), Text::Off),
                _ if self.launch.simulation.is_some() => "PCM",
                _ if self.audio_sync.as_ref().is_some_and(|sync| !sync.report.lock().unwrap().error.is_empty()) => {
                    return c.status(Kind::Row, t(Text::AudioFormat), Text::Unavailable);
                }
                _ if self.capture.as_ref().and_then(Capture::embedded_audio).is_some() => "Media Foundation · PCM",
                AudioChoice::Endpoint(_) => "WASAPI",
                AudioChoice::Embedded => "Media Foundation · PCM",
                AudioChoice::Auto if self.audio.is_some() => "WASAPI",
                AudioChoice::Auto => t(Text::Auto),
            }
        } else {
            MISSING
        };
        c.row(Text::AudioFormat, audio);
    }

    fn frame_card(&self, c: &mut Cards, cfg: Settings, connected: bool, playing: bool) {
        let s = &self.last;
        let lang = c.lang;
        let t = |key| lang.text(key);
        let xess = cfg.backend == Backend::Xess;
        let enabled = cfg.generation_enabled;
        let failed = connected && !s.backend_error.is_empty();
        c.status(
            Kind::Section,
            t(Text::Frames),
            state(enabled, connected, s.active_backend == Some(cfg.backend), failed),
        );
        if self.features.has_generation() {
            c.row(Text::Engine, cfg.backend.label());
            let tier = [Text::Low, Text::Medium, Text::High][cfg.quality.min(2) as usize];
            let quality = if xess {
                MISSING
            } else if cfg.backend == Backend::Memc {
                t(match cfg.memc_preset {
                    MemcPreset::Performance => Text::Performance,
                    MemcPreset::Standard => Text::VsrStandard,
                })
            } else {
                t(tier)
            };
            c.row(Text::QualityTier, quality);
            c.row(Text::Factor, &format!("{}×", cfg.selected_multiplier()));
        } else {
            c.row(Text::Engine, t(Text::Unavailable));
            c.row(Text::QualityTier, MISSING);
            c.row(Text::Factor, MISSING);
        }
        let boost = enabled && cfg.vfg_performance && cfg.supports_vfg_indexing();
        c.status(
            Kind::Row,
            t(Text::VfgPerformance),
            state(boost, connected, s.vfg_indexed, failed || !s.vfg_index_error.is_empty()),
        );
        let unique = s.live_input.filter(|_| playing).map(|[_, fps]| format!("{} FPS", lang.fps(fps)));
        c.row(Text::UniqueFps, unique.as_deref().unwrap_or(MISSING));
    }

    fn flow_card(&self, c: &mut Cards, cfg: Settings, connected: bool) {
        let enabled = cfg.needs_flow(cfg.neural_rendering, true);
        let status = state(enabled, connected, self.last.flow_active, !self.last.flow_error.is_empty());
        c.status(Kind::Section, c.lang.text(Text::FlowTab), status);
        let flow = cfg.flow;
        c.row(Text::Engine, flow.provider.label());
        c.row(Text::FlowScale, &format!("{}%", flow.scale.percent()));
    }

    fn image_card(&self, c: &mut Cards, cfg: Settings, connected: bool) {
        let s = &self.last;
        let video = cfg.video;
        c.section(Text::Image, "");
        let error = match video.upscaler {
            Upscaler::Off => false,
            Upscaler::Vsr => !s.rtx_video.vsr_error.is_empty(),
            _ => !s.spatial_video.error.is_empty(),
        };
        let algorithm = video.upscaler.label(c.lang);
        if connected && error {
            c.row(Text::Upscaler, &format!("{algorithm} · {}", c.lang.text(Text::Unavailable))).badge = Badge::Warning;
        } else {
            c.row(Text::Upscaler, algorithm).badge =
                if video.upscaler == Upscaler::Off { Badge::Off } else { Badge::On };
        }
        c.row(Text::WhiteBalance, cfg.white_balance.label(c.lang)).badge =
            if cfg.white_balance == WhiteBalance::Off { Badge::Off } else { Badge::On };
        c.status(
            Kind::Row,
            c.lang.text(Text::RtxHdr),
            state(video.hdr, connected, s.video_effects & HDR != 0, !s.rtx_video.hdr_error.is_empty()),
        );
    }

    fn sync_card(&self, c: &mut Cards, cfg: Settings, connected: bool) {
        let s = &self.last;
        let lang = c.lang;
        let xess = cfg.active_backend() == Some(Backend::Xess);
        c.section(Text::Sync, "");
        c.row(Text::Latency, lang.text(Text::BalancedLatency));
        c.row(
            Text::DisplaySync,
            lang.text(match s.display_sync.filter(|_| connected).unwrap_or(cfg.display_sync) {
                DisplaySync::Vsync => Text::Vsync,
                DisplaySync::Vrr => Text::Vrr,
            }),
        );
        let reflex = s.reflex.details;
        let failed = matches!(reflex.state(), ReflexState::Unavailable | ReflexState::Error | ReflexState::Stalled);
        let enabled = !xess && (cfg.reflex.enabled() || (connected && reflex.driver_enabled == 1));
        c.status(Kind::Row, "NVIDIA Reflex", state(enabled, connected, reflex.driver_enabled == 1, failed));
    }

    fn nr_card(&self, c: &mut Cards, cfg: Settings, connected: bool) {
        let s = &self.last;
        let lang = c.lang;
        let status =
            state(cfg.neural_rendering, connected, s.nr_applied, !s.nr_error.is_empty() && s.nr_model.is_none());
        c.status(Kind::Section, lang.text(Text::NrTab), status);
        let model = s.nr_model.filter(|_| connected && cfg.neural_rendering).unwrap_or(cfg.nr_model());
        c.row(
            Text::Model,
            lang.text(match model.edition {
                NrEdition::Official => Text::Official,
                NrEdition::Compatible => Text::Compatible,
            }),
        );
        c.row(Text::ModelPreset, model.preset.name());
        c.row(
            Text::NrStyle,
            lang.text([Text::DefaultStyle, Text::NaturalStyle, Text::CinematicStyle][cfg.nr_tuning.style as usize]),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_badges_follow_feature_state_in_every_language() {
        for lang in Language::ALL {
            let mut cards = Cards { rows: vec![], lang };
            for (status, text, badge) in [
                (state(false, true, false, true), Text::Off, Badge::Off),
                (state(true, false, false, false), Text::On, Badge::On),
                (state(true, true, true, false), Text::On, Badge::On),
                (state(true, true, false, false), Text::Inactive, Badge::Warning),
                (state(true, true, false, true), Text::Unavailable, Badge::Warning),
            ] {
                for kind in [Kind::Section, Kind::Row] {
                    cards.status(kind, lang.text(Text::Frames), status);
                    let row = cards.rows.last().unwrap();
                    assert!(row.kind == kind);
                    assert_eq!(row.badge, badge);
                    assert_eq!(row.value, wide(lang.text(text)));
                }
            }
            assert_eq!(cards.row(Text::SignalSource, lang.text(Text::Off)).badge, Badge::None);
        }
    }

    #[test]
    fn resources_keep_missing_separate_from_zero_and_clamp_full_rings() {
        let mut cards = Cards { rows: vec![], lang: Language::Hans };
        cards.resources(HardwareSample {
            cpu: 0.,
            gpu: f32::NAN,
            ram_used: 1,
            ram_total: 0,
            vram_used: 11,
            vram_total: 10,
        });
        let rings: Vec<_> = cards.rows.iter().filter(|r| r.kind == Kind::Ring).collect();
        assert_eq!(rings.iter().map(|r| r.fraction).collect::<Vec<_>>(), [0., -1., -1., 1.]);
        assert_eq!(rings[0].value, wide("0%"));
        assert_eq!(rings[1].value, wide(MISSING));
        assert_eq!(rings[3].value, wide("100%"));
    }

    #[test]
    fn latency_scales_totals_and_passes_separately_and_clears_bars_on_pause() {
        let mut cards = Cards { rows: vec![], lang: Language::Fr };
        let mut s = Snapshot::default();
        s.live_ms.submit = Some(12.);
        s.live_ms.display = Some(18.);
        s.stages[Stage::Upload as usize] = Some([0.6, 123.]);
        s.stages[Stage::Queue as usize] = Some([0., 5.]);
        s.stages[Stage::SyncPresent as usize] = Some([f64::NAN, 1.]);
        cards.latency(&s, Settings::default(), true, true);
        let reading = |key| cards.rows.iter().find(|r| r.label == wide(Language::Fr.text(key))).unwrap();
        assert_eq!(reading(Text::SubmissionLatency).fraction, 0.6);
        assert_eq!(reading(Text::DisplayEstimate).fraction, 0.9);
        assert_eq!(reading(Text::ProcessingTime).value, wide("0–1 ms"));
        assert_eq!(reading(Text::Upload).fraction, 0.6);
        assert_eq!(reading(Text::Upload).value, wide("0,60 ms"));
        assert_eq!(reading(Text::Queue).fraction, 0.);
        assert_eq!(reading(Text::SyncPresent).fraction, -1.);
        cards.rows.clear();
        cards.latency(&s, Settings::default(), false, true);
        assert!(
            cards
                .rows
                .iter()
                .filter(|r| matches!(r.kind, Kind::Timing | Kind::Total))
                .all(|r| r.fraction < 0. && r.value == wide(MISSING))
        );
    }

    #[test]
    fn trend_preserves_missing_seconds_and_expires_old_points() {
        let mut trend = Trend::<2>::default();
        let start = trend.origin;
        trend.push(start, [20., -1.]);
        trend.push(start + Duration::from_millis(250), [25., -1.]);
        let now = start + Duration::from_secs(2);
        trend.push(now, [30., 18.]);
        let [fps, low] = trend.lines(now);
        assert_eq!(&fps[28..], &[25., -1., 30.]);
        assert_eq!(&low[28..], &[-1., -1., 18.]);
        assert_eq!(trend.lines(now + Duration::from_secs(31)), [[-1.; POINTS]; 2]);
        let start = trend.origin + Duration::from_secs(40);
        trend.push(start + Duration::from_millis(950), [20., -1.]);
        trend.push(start + Duration::from_millis(2030), [40., 30.]);
        let [fps, low] = trend.lines(start + Duration::from_millis(2100));
        assert_eq!(&fps[28..], &[20., 30., 40.]);
        assert_eq!(&low[28..], &[-1., -1., 30.]);
    }
}
