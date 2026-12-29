use crate::{
    audio::{self, AudioWorker, AvSync},
    capture::{self, Capture, EmbeddedAudioRecovery, Input, MediaFoundation},
    capture_settings::{AudioChoice, CapturePreferences, CaptureSettings},
    dialog::{self, TBM_GETPOS},
    file_playback::{self, Phase},
    i18n::{Language, Text},
    pipeline::{Command, Viewport, Worker, WorkerConfig},
    settings::{
        Backend, DedupMode, DisplaySync, FlowPreset, FlowProvider, FlowScale, MemcPreset, NrEdition, NrPreset, NrStyle,
        NrTuning, ReflexMode, Settings, Upscaler,
    },
    simulation::{self, Playback, Simulation, SimulationAudio},
    statistics::Snapshot,
    video::{Feed, PixelFormat, Rate, Signal, Transfer},
    wide,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::c_void,
    path::PathBuf,
    ptr,
    sync::Arc,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        BLACK_BRUSH, GetMonitorInfoW, GetStockObject, HBRUSH, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
        MonitorFromWindow,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::*,
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext},
        Input::KeyboardAndMouse::{EnableWindow, GetFocus},
        WindowsAndMessaging::*,
    },
};
use windows_core::{PCWSTR, w};

#[cfg(test)]
mod audit;
mod capture_panel;
mod changes;
mod dashboard;
mod hardware;
mod launch;
mod layout;
mod meters;
mod overlays;
mod panel;
mod recording;
mod sources;
mod surface;
mod vfg_notice;
use crate::settings::{
    Appearance, BalanceView, FpsPosition, FpsSize, Hud, Theme, VideoEnhancement, VsrModel, WhiteBalance,
};
use sources::*;
use surface::{Controls, enabled};

const BRAND: usize = 10;
const LANGUAGE: usize = 11;
const WM_REFRESH_LANGUAGE: u32 = WM_APP + 1;
const WM_RESTORE_DEFAULTS: u32 = WM_APP + 2;
const WM_APPEARANCE: u32 = WM_APP + 3;
const WM_COLOR_THEME: u32 = WM_APP + 4;
const WM_COMPUTE_GPU: u32 = WM_APP + 5;
const SETTINGS: usize = 14;
const WM_RECORD_SETTING: u32 = WM_APP + 6;
const RECORD: usize = 266;
const REC_NOTE: usize = 267;
const TAB: usize = 20; // Preserve existing control IDs independently of sidebar order.
const FLOW_PAGE: usize = 2;
const IMAGE_PAGE: usize = 3;
const SYNC_PAGE: usize = 4;
const NR_PAGE: usize = 5;
const DASH_PAGE: usize = 6;
const HUD_PAGE: usize = 7;
const HUD_TAB: usize = TAB - 2;
const FPS_OVERLAY: usize = 67;
const FPS_POSITION: usize = 68;
const FPS_SIZE: usize = 69;
const HUD_LOCK: usize = 70;
const HUD_CROSSHAIR: usize = 71;
const HUD_SUBTITLES: usize = 72;
const HUD_DYNAMIC: usize = 73;
const HUD_ANTI_FLICKER: usize = 74;
const HUD_ALL: usize = 75;
const HUD_OPTIONS: [usize; 5] = [HUD_LOCK, HUD_DYNAMIC, HUD_CROSSHAIR, HUD_SUBTITLES, HUD_ANTI_FLICKER];
const DASH_TAB: usize = TAB - 1;
const LAST_TAB: usize = TAB + NR_PAGE;
const DASH_BODY: usize = 36;
const FULLSCREEN_HINT: usize = 37;
const PERFORMANCE_HINT: usize = 40;
const FULLSCREEN_TIMEOUT: Duration = Duration::from_secs(5);
const HEADING: usize = 33;
const OUTPUT_RATES: usize = 34;
const RATE_WARNING: usize = 39;
const DIVIDER: usize = 35;
const HINT: usize = 26;
const EMPTY: usize = 27;
const STATUS: usize = 28;
const TIME: usize = 29;
const REFRESH: usize = 30;
const CAPTURE_APPLY: usize = 31;
const CAPTURE_CANCEL: usize = 32;
const RESOLUTION: usize = 201;
const RATE: usize = 202;
const FORMAT: usize = 203;
const AUDIO: usize = 204;
const UPSCALER: usize = 220;
const SECTION_RULE: usize = 221;
const HDR: usize = 222;
const REFLEX_RULE: usize = 223;
const PEAK: usize = 224;
const GRAY: usize = 226;
const CONTRAST: usize = 228;
const SATURATION: usize = 230;
const NIS_SHARP: usize = 232;
const AUTO_PEAK: usize = 234;
const FSR_ATTENUATION: usize = 236;
const SHARP_FIELDS: [(Text, usize, (i32, i32)); 2] =
    [(Text::Sharpness, NIS_SHARP, (0, 100)), (Text::FsrAttenuation, FSR_ATTENUATION, (0, 20))];

fn slider_text(id: usize, value: i32) -> String {
    match id {
        FSR_ATTENUATION => format!("{:.1}", f64::from(value) / 10.),
        _ => value.to_string(),
    }
}
const LEVEL: usize = 240;
const NGU_STATUS: usize = 244;
const NGU_IMPORT: usize = 245;
const NGU_MODE: usize = 246;
const NGU_QUALITY: usize = 247;
const NGU_PRECISION: usize = 248;
const WHITE_BALANCE: usize = 249;
const BALANCE_STRENGTH: usize = 260;
const BALANCE_VIEW: usize = 261;
const VSR_STANDARD: usize = 258;
const VSR_HIGH_BITRATE: usize = 259;
const CAPTION: usize = 300;
const FIELDS: [(Text, usize, (i32, i32)); 4] = [
    (Text::PeakBrightness, PEAK, VideoEnhancement::PEAK),
    (Text::MiddleGray, GRAY, VideoEnhancement::MIDDLE_GRAY),
    (Text::Contrast, CONTRAST, VideoEnhancement::ADJUSTMENT),
    (Text::Saturation, SATURATION, VideoEnhancement::ADJUSTMENT),
];

const INPUT: usize = 100;
const START: usize = 101;
const BACKEND: usize = 102;
const MULTIPLIER: usize = 103;
const QUALITY: usize = 104;
const MOTION: usize = 105;
const FLOW: usize = 106;
const FLOW_PRESET: usize = 115;
const FLOW_SCALE: usize = 116;
const FLOW_OVERLAY: usize = 117;
const NR: usize = 118;
const NR_SCALE: usize = 119;
const NR_ENABLE: usize = 130;
const NR_MOTION: usize = 131;
const NR_STYLE: usize = 132;
const NR_MASK: usize = 133;
const NR_PRESET_A: usize = 134;
const NR_PRESET_B: usize = 135;
const NR_INTENSITY: usize = 250;
const NR_TONE: usize = 252;
const NR_STRUCTURE: usize = 254;
const NR_SKIN: usize = 256;
const NR_FIELDS: [(Text, usize, (i32, i32)); 4] = [
    (Text::NrIntensity, NR_INTENSITY, NrTuning::STRENGTH),
    (Text::NrLocalTone, NR_TONE, NrTuning::STRENGTH),
    (Text::NrLocalStructure, NR_STRUCTURE, NrTuning::STRENGTH),
    (Text::NrSkinStructure, NR_SKIN, NrTuning::STRENGTH),
];
const METERS: usize = 107;
const PERFORMANCE: usize = 108;
const FULLSCREEN: usize = 109;
const GENERATION: usize = 110;
const VFG_PERFORMANCE: usize = 111;
const PLAY_PAUSE: usize = 113;
const TIMELINE: usize = 114;
const DEDUP: usize = 120;
const VRR: usize = 122;
const BALANCED: usize = 125;
const SYNC_SECTION: usize = 127;
const VSYNC: usize = 128;
const REFLEX: usize = 129;
const SIMULATED_DEVICE: &str = "simulation";
const TIMELINE_STEPS: i32 = 10_000;
const VIDEO_AREA_CLASS: PCWSTR = w!("HalcyonVideoArea");
const PREVIEW_CLASS: PCWSTR = w!("HalcyonPreview");

#[derive(Default)]
struct Launch {
    #[cfg(test)]
    mock_device: bool,
    simulation: Option<Simulation>,
    file: Option<PathBuf>,
    report: Option<PathBuf>,
    trace: Option<PathBuf>,
    display_hz: Option<f64>,
    settings: Option<Settings>,
    fullscreen: bool,
    foreground: bool,
    fullscreen_range: Option<(u32, u32)>,
}

pub(crate) fn show_startup_error(error: &str) {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("{error}");
    } else {
        dialog::error(None, "Halcyon-Vision", error);
    }
}

#[derive(Default)]
struct WindowState {
    app: RefCell<Option<App>>,
    display: RefCell<crate::power::DisplayPower>,
    audio_wake_pending: Cell<bool>,
}

struct App {
    record: recording::Recording,
    window: HWND,
    controls: Controls,
    page: usize,
    source: Source,
    speed: usize,
    remote: crate::remote::Config,
    pairing: Option<crate::remote::Pairing>,
    stream: Option<crate::remote::Stream>,
    remote_note: Option<Text>,
    capture_panel: Option<capture_panel::CapturePanel>,
    vsr_available: bool,
    rtx_hdr_available: bool,
    vsr_fallback: bool,
    high_bitrate_available: bool,
    ngu_imported: bool,
    rtx_probe: Option<(std::thread::JoinHandle<u32>, Upscaler)>,
    features: crate::gpu::Features,
    nr_editions: u32,
    adapters: Vec<crate::gpu::Adapter>,
    gpu_luid: u64,
    probe_luid: u64,
    defaults: Settings,
    hdr_available: bool,
    display_peak: u32,
    frame_size: (i32, i32),
    render_view: Option<Viewport>,
    placements: Vec<layout::Placement>,
    video_bounds: Option<(i32, i32, i32)>,
    layout_dpi: i32,
    process_start: Instant,
    launch: Launch,
    config: Settings,
    capture_preferences: CapturePreferences,
    inputs: Vec<Input>,
    capture: Option<Capture>,
    refresh_panel: bool,
    reconnect: Option<Instant>,
    reopen_after: Instant,
    embedded_audio_recovery: EmbeddedAudioRecovery,
    playback: Option<Playback>,
    file: Option<file_playback::Playback>,
    file_name: String,
    scrubbing: bool,
    previous_transport: Option<(Text, String, bool)>,
    audio: Option<AudioWorker>,
    audio_sync: Option<Arc<AvSync>>,
    trace: Option<Arc<crate::latency_trace::LatencyTrace>>,
    worker: Option<Worker>,
    end_at: Option<Instant>,
    vfg_notice: vfg_notice::Notice,
    overlays: overlays::Overlays,
    fullscreen: Option<Fullscreen>,
    user_error: bool,
    previous_status: String,
    output_rates: String,
    fps_text: Option<String>,
    meters_open: bool,
    gpu_monitor: OnceCell<meters::GpuMonitor>,
    dashboard: RefCell<dashboard::DashboardView>,
    timer_active: bool,
    last: Snapshot,
    media: Option<MediaFoundation>,
}

struct Fullscreen {
    window_style: i32,
    window_rect: RECT,
    last_pointer: Option<POINT>,
    last_motion: Instant,
    cursor_hidden: bool,
    hint_until: Option<Instant>,
}

impl Fullscreen {
    fn new(window_style: i32, window_rect: RECT) -> Self {
        let now = Instant::now();
        Self {
            window_style,
            window_rect,
            last_pointer: cursor_position(),
            last_motion: now,
            cursor_hidden: false,
            hint_until: Some(now + FULLSCREEN_TIMEOUT),
        }
    }
}

fn monitor_rect(window: HWND) -> Option<RECT> {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut info) }
        .as_bool()
        .then_some(info.rcMonitor)
}

fn cursor_position() -> Option<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok().map(|_| point)
}

fn pointer_over(window: HWND) -> Option<POINT> {
    cursor_position().filter(|point| unsafe { GetAncestor(WindowFromPoint(*point), GA_ROOT) == window })
}

fn set_player_cursor(hidden: bool) {
    unsafe {
        if hidden {
            SetCursor(None);
        } else if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
            SetCursor(Some(arrow));
        }
    }
}

impl App {
    fn new(window: HWND, launch: Launch, process_start: Instant) -> Result<Self, String> {
        let media = if launch.simulation.is_some() { None } else { MediaFoundation::start().ok() };
        let inputs = if media.is_some() { capture::inputs().unwrap_or_default() } else { Vec::new() };
        let adapters = crate::gpu::adapters();
        let auto = adapters.first().map_or(0, |a| a.luid);
        let mut device = auto;
        let mut profile = hardware::profile(device);
        let auto_defaults = profile.2;
        let (mut config, legacy) = match launch.settings {
            Some(settings) => (settings, Upscaler::Off),
            None => Settings::load(auto_defaults, |s| {
                let luid = hardware::choose(&adapters, s);
                if luid != device {
                    device = luid;
                    profile = hardware::profile(luid);
                }
                profile.2
            })
            .map_err(|e| format!("settings.ini: {e}"))?,
        };
        let gpu_luid = hardware::choose(&adapters, config);
        let (nr_editions, features, defaults) = if gpu_luid == device { profile } else { hardware::profile(gpu_luid) };
        let rtx_probe = hardware::probe(gpu_luid, &launch, legacy);
        let vsr_fallback = rtx_probe.is_none() && config.video.upscaler == Upscaler::Vsr;
        if vsr_fallback {
            config.video.upscaler = legacy;
        }
        let capture_preferences = if let Some(simulation) = launch.simulation {
            let mut preferences = CapturePreferences::default();
            let audio = if simulation.audio.is_some() { AudioChoice::Embedded } else { AudioChoice::Off };
            preferences.set(SIMULATED_DEVICE.into(), CaptureSettings { audio, ..Default::default() });
            preferences
        } else {
            CapturePreferences::load().map_err(|e| format!("capture.ini: {e}"))?
        };
        let instance = unsafe { GetModuleHandleW(None).map_err(|error| error.to_string())?.into() };
        let controls = Controls::new(window, instance, config)?;
        let (hdr_available, display_peak) = controls.hdr_output();
        let simulated = launch.simulation.is_some();
        let remote = if simulated { Ok(Default::default()) } else { crate::remote::Config::load() };
        let remote_note = remote.is_err().then_some(Text::PairingUnavailable);
        let remote = remote.unwrap_or_default();
        label(controls[HOST], &remote.host);

        let mut app = Self {
            record: recording::Recording::new(if simulated {
                Default::default()
            } else {
                crate::recording::Config::load()
            }),
            window,
            controls,
            page: if simulated { IMAGE_PAGE } else { 0 },
            source: if simulated { Source::Card } else { Source::Choose },
            speed: NORMAL_SPEED,
            remote,
            remote_note,
            pairing: None,
            stream: None,
            capture_panel: None,
            vsr_available: false,
            rtx_hdr_available: false,
            vsr_fallback,
            high_bitrate_available: crate::gpu::high_bitrate_runtime_present(&crate::storage::runtime("nvidia-vfg")),
            ngu_imported: config.video.upscaler == Upscaler::Ngu && crate::ngu::load().is_some(),
            rtx_probe,
            features,
            nr_editions,
            adapters,
            gpu_luid,
            probe_luid: gpu_luid,
            defaults,
            hdr_available,
            display_peak,
            frame_size: (0, 0),
            render_view: None,
            placements: Vec::new(),
            video_bounds: None,
            layout_dpi: 0,
            process_start,
            launch,
            config,
            capture_preferences,
            media,
            inputs,
            capture: None,
            refresh_panel: false,
            reconnect: None,
            reopen_after: Instant::now(),
            embedded_audio_recovery: EmbeddedAudioRecovery::default(),
            playback: None,
            file: None,
            file_name: String::new(),
            scrubbing: false,
            previous_transport: None,
            audio: None,
            audio_sync: None,
            trace: None,
            worker: None,
            end_at: None,
            vfg_notice: vfg_notice::Notice::default(),
            overlays: overlays::Overlays::default(),
            fullscreen: None,
            user_error: false,
            previous_status: String::new(),
            output_rates: String::new(),
            fps_text: None,
            meters_open: false,
            gpu_monitor: OnceCell::new(),
            dashboard: RefCell::default(),
            timer_active: false,
            last: Snapshot::default(),
        };
        app.labels();
        app.layout();
        app.tick();
        Ok(app)
    }

    fn start(&mut self) {
        self.start_attempt(capture::Attempts::default());
    }

    fn start_attempt(&mut self, attempts: capture::Attempts) {
        if self.worker.is_some() || self.source != Source::Card {
            return;
        }
        let Some(id) = self.device_id() else { return };
        let settings = self.capture_preferences.get(id);
        let sync = (settings.audio != AudioChoice::Off).then(|| Arc::new(AvSync::default()));
        let requested = if self.launch.simulation.is_some() { self.process_start } else { Instant::now() };
        self.trace = self.launch.trace.as_ref().map(|_| Arc::new(crate::latency_trace::LatencyTrace::new()));
        let feed = Arc::new(Feed::new(self.trace.clone()));
        // Capture can deliver short pictures while the renderer is opening.
        feed.set_dedup(self.config.dedup);
        let audio_source = if let Some(mut simulation) = self.launch.simulation {
            let mode = settings.mode;
            if mode != Default::default() {
                let selected =
                    simulation::capabilities().modes.into_iter().filter(|&m| mode.accepts(m)).min_by_key(|m| {
                        (
                            (m.width, m.height) != (simulation.width, simulation.height),
                            m.rate != simulation.rate,
                            m.pixel.capture_priority(),
                        )
                    });
                if let Some(m) = selected {
                    (simulation.width, simulation.height, simulation.rate, simulation.pixel) =
                        (m.width, m.height, m.rate, m.pixel);
                }
                simulation.transfer = settings.transfer.unwrap_or_default();
            }
            let (sender, source) = if sync.is_some() {
                let (sender, receiver) = audio::pcm_channel();
                (Some(sender), Some(audio::Source::Embedded(receiver)))
            } else {
                (None, None)
            };
            self.playback = Some(Playback::start(simulation, feed.clone(), sender));
            self.end_at.get_or_insert(Instant::now() + Duration::from_secs(u64::from(simulation.seconds)));
            source
        } else {
            let Some(input) = self.input() else { return };
            match Capture::attempt(input, feed.clone(), &settings, sync.as_ref(), attempts) {
                Ok((capture, source)) => {
                    self.refresh_panel = true;
                    self.capture = Some(capture);
                    source
                }
                Err(error) => {
                    self.last = Snapshot { detail: error.to_string(), signal: Signal::Error, ..Snapshot::default() };
                    if let Some(path) = &self.launch.report {
                        let _ = crate::storage::write_text(path, &self.last.json(&self.vfg_notice.history));
                    }
                    self.user_error = true;
                    return;
                }
            }
        };
        self.start_worker(feed, requested, sync.clone());
        if let Some(sync) = sync {
            self.start_capture_audio(audio_source, &sync);
        }
        self.labels();
    }

    fn start_capture_audio(&mut self, source: Option<audio::Source>, sync: &Arc<AvSync>) {
        if let Some(source) = source {
            match AudioWorker::start(source, sync.clone()) {
                Ok(worker) => self.audio = Some(worker),
                Err(error) => sync.error(error.to_string()),
            }
        } else {
            sync.error("The capture device does not offer usable embedded PCM audio.");
        }
    }

    fn resume_capture_audio(&mut self) {
        if let Some(audio) = &self.audio {
            audio.reopen();
        }
        if self.capture.as_ref().and_then(Capture::embedded_audio).is_some() {
            self.embedded_audio_recovery.after_wake(Instant::now());
        }
    }

    fn check_embedded_audio(&mut self) {
        let status = self.capture.as_ref().and_then(Capture::embedded_audio);
        // Automatic selection can find a working Windows input before the
        // embedded stream is available again. Its first playout confirms it.
        let fallback_playing = self.embedded_audio_recovery.pending()
            && status.is_none()
            && self.audio.is_some()
            && self.audio_sync.as_ref().is_some_and(|sync| sync.report.lock().unwrap().delay_ms.is_some());
        if !self.embedded_audio_recovery.restart_due(status, fallback_playing, Instant::now()) {
            return;
        }

        self.reopen_card();
    }

    fn update_card(&mut self) {
        if self.source != Source::Card || self.worker.is_none() || self.launch.simulation.is_some() {
            return;
        }
        let now = Instant::now();
        let Some(id) = self.device_id() else { return };
        let saved = self.capture_preferences.get(id);
        if let Some(c) = &mut self.capture {
            let (changed, reopen) = c.refresh(now, &saved);
            self.refresh_panel |= changed;
            if reopen {
                self.reconnect = Some(now.max(self.reopen_after))
            }
        }
        if self.reconnect.is_some_and(|t| now >= t) {
            self.reopen_card();
        }
        if self.refresh_panel && ![RESOLUTION, RATE, FORMAT, AUDIO].iter().any(|&id| combo_open(self.controls[id])) {
            self.refresh_panel = false;
            if let (Some(c), Some(panel)) = (&self.capture, &mut self.capture_panel) {
                panel.refresh(self.window, &c.capabilities, &saved);
                self.labels();
                self.layout();
            }
        }
    }

    fn reopen_card(&mut self) {
        self.reopen_attempt(capture::Attempts::default());
    }
    fn reopen_attempt(&mut self, attempts: capture::Attempts) {
        let (Some(worker), sync, Some(index)) =
            (&self.worker, self.audio_sync.clone(), selection(self.controls[INPUT]))
        else {
            return;
        };
        let Some(input) = self.inputs.get(index) else { return };
        let feed = worker.feed.clone();
        let rechecked = self.capture.as_ref().and_then(|c| c.rechecked);
        self.audio = None;
        self.capture = None;
        feed.discontinuity();
        if let Some(s) = &sync {
            s.error(String::new())
        }
        let settings = self.capture_preferences.get(&input.id);
        self.reconnect = None;
        self.reopen_after = Instant::now() + Duration::from_secs(3);
        match Capture::attempt(input, feed.clone(), &settings, sync.as_ref(), attempts) {
            Ok((mut capture, source)) => {
                capture.rechecked = rechecked;
                self.capture = Some(capture);
                self.refresh_panel = true;
                if let Some(s) = sync {
                    self.start_capture_audio(source, &s)
                }
            }
            Err(error) => {
                let message = format!("Reconnecting capture ({error}).");
                if let Some(s) = sync {
                    s.error(message.clone())
                }
                feed.signal(Signal::Lost, message);
                self.reconnect = Some(self.reopen_after);
            }
        }
    }

    fn import_ngu(&mut self) {
        let lang = self.config.language;
        let result = match dialog::open_ngu(self.window, lang) {
            Ok(Some(path)) => crate::ngu::import(&path).map_err(|err| {
                if err.kind() == std::io::ErrorKind::InvalidData {
                    lang.text(Text::InvalidNgu).to_owned()
                } else {
                    err.to_string()
                }
            }),
            Ok(None) => return,
            Err(err) => Err(err.to_string()),
        };
        self.ngu_imported = crate::ngu::load().is_some();
        self.upscaler_labels();
        if self.config.video.upscaler == Upscaler::Ngu {
            self.persist(true);
        }
        if let Err(message) = result {
            dialog::error(Some(self.window), lang.text(Text::NguInstallFailed), &message);
        }
    }

    fn open_video(&mut self) {
        let language = self.config.language;
        match dialog::open_video(self.window, language) {
            Ok(Some(path)) => self.start_file(path),
            Ok(None) => {}
            Err(error) => dialog::error(Some(self.window), language.text(Text::VideoUnavailable), &error.to_string()),
        }
    }

    fn start_file(&mut self, path: PathBuf) {
        let requested = Instant::now();
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        self.stop();
        self.source = Source::Video;
        self.page = 0;
        self.speed = NORMAL_SPEED;
        self.trace = self.launch.trace.as_ref().map(|_| Arc::new(crate::latency_trace::LatencyTrace::new()));
        let feed = Arc::new(Feed::for_file(self.trace.clone()));
        let sync = Arc::new(AvSync::default());
        self.capture_panel = None;
        self.file = Some(file_playback::Playback::start(path, feed.clone(), sync.clone()));
        label(self.window, &format!("Halcyon-Vision · {name}"));
        self.file_name = name;
        self.start_worker(feed, requested, Some(sync));
        self.labels();
        self.layout();
        self.tick();
    }

    fn native_hdr(&self) -> bool {
        self.worker.is_some() && self.last.source.is_some_and(|format| format.is_hdr())
    }

    fn worker_settings(&self) -> Settings {
        let mut settings = self.config;
        settings.adapter_key = 0; // A preference change never reconfigures a running worker.
        settings.nr_edition = settings.nr_edition.for_adapter(self.nr_editions);
        settings.neural_rendering &= self.nr_editions != 0;
        // Keep the preferred algorithm in the profile. The UI and the worker
        // both use the compatible choice for the actual session device.
        if let Some(backend) = self.features.backend(settings.backend) {
            settings.backend = backend;
        } else {
            settings.generation_enabled = false;
        }
        if !self.features.reflex {
            settings.reflex = ReflexMode::Bypass;
        }
        settings.video.hdr &= self.hdr_available && self.rtx_hdr_available;
        if !self.high_bitrate_available {
            settings.video.vsr_model = VsrModel::Standard;
        }
        // Keep the saved motion preference until XeSS-FG is enabled.
        if settings.active_backend() != Some(Backend::Xess) {
            settings.flow.enabled = false;
        }
        if self.file.is_some() {
            // The file clock already supplies the cadence and the original frames.
            settings.dedup = DedupMode::Off;
        }
        if settings.video.upscaler == Upscaler::Ngu && !self.ngu_imported {
            settings.video.upscaler = Upscaler::Off;
        }
        // NGX teardown is device-wide. Start preview and spatial filters
        // immediately, but never let a probe shut down a live RTX session.
        if self.rtx_probe.is_some() {
            settings.video.hdr = false;
            if settings.video.upscaler == Upscaler::Vsr {
                settings.video.upscaler = Upscaler::Off;
            }
        }
        settings
    }

    fn finish_rtx_probe(&mut self) {
        if !self.rtx_probe.as_ref().is_some_and(|(probe, _)| probe.is_finished()) {
            return;
        }
        let previous = self.worker_settings();
        let (probe, legacy) = self.rtx_probe.take().unwrap();
        let supported = probe.join().unwrap_or_default();
        if self.probe_luid != self.gpu_luid {
            self.start_gpu_probe();
            if self.rtx_probe.is_some() {
                return;
            }
            self.vsr_available = false;
        } else {
            self.vsr_available = supported & crate::gpu::VSR != 0;
            self.rtx_hdr_available = supported & crate::gpu::HDR != 0;
        }
        if !self.vsr_available && self.config.video.upscaler == Upscaler::Vsr {
            self.vsr_fallback = true;
            self.last.fallbacks.note(crate::fallbacks::Reason::Vsr);
            self.config.video.upscaler = legacy;
        }
        let settings = self.worker_settings();
        if settings != previous
            && let Some(worker) = &self.worker
        {
            worker.send(Command::Settings(settings));
        }
        self.labels();
        if self.page == IMAGE_PAGE {
            self.layout();
        }
    }

    fn start_worker(&mut self, feed: Arc<Feed>, requested: Instant, sync: Option<Arc<AvSync>>) {
        self.user_error = false;
        self.render_view = None;
        self.last = Snapshot::default();
        self.vfg_notice = vfg_notice::Notice::default();
        if self.vsr_fallback {
            self.last.fallbacks.note(crate::fallbacks::Reason::Vsr);
        }
        unsafe {
            let _ = ShowWindow(self.controls.video, SW_SHOWNA);
        }
        self.refresh_hardware(self.launch.simulation.is_none());
        self.worker = Some(Worker::start(
            self.controls.video,
            feed,
            sync.clone(),
            WorkerConfig {
                adapter: self.gpu_luid,
                settings: self.worker_settings(),
                process_start: requested,
                simulated: self.launch.simulation.is_some(),
                display_hz: self.launch.display_hz,
            },
        ));
        self.audio_sync = sync;
        self.settings_dialog(false);
        self.sync_dashboard();
        self.update_timer();
        self.layout();
    }

    fn stop(&mut self) {
        self.pairing = None;
        if self.stream.take().is_some() {
            label(self.window, "Halcyon-Vision");
        }
        self.clear_codes();
        self.vfg_notice.interrupt();
        self.reconnect = None;
        self.refresh_panel = false;
        self.embedded_audio_recovery = EmbeddedAudioRecovery::default();
        let was_running = self.worker.is_some();
        self.audio = None;
        let was_file = self.file.is_some();
        self.file = None;
        self.file_name.clear();
        self.dashboard.get_mut().reset_output();
        self.fps_text = None;
        self.scrubbing = false;
        if let Some(worker) = self.worker.take() {
            let stats = worker.stats.clone();
            drop(worker);
            let mut snapshot = stats.lock().unwrap().clone();
            snapshot.fallbacks.merge(&self.last.fallbacks);
            self.last = snapshot;
            self.reconcile_nr_model();
        }
        if let Some(sync) = self.audio_sync.take() {
            self.last.audio = Some(sync.snapshot());
        }
        self.last.collect_fallbacks();
        self.capture = None;
        self.playback = None;
        if let (Some(path), Some(trace)) = (&self.launch.trace, self.trace.take())
            && let Err(error) = trace.write(path)
        {
            self.last.detail = format!("Write timing trace: {error}");
            self.last.signal = Signal::Error;
        }
        if was_running && self.launch.simulation.is_some() && self.config.performance {
            eprintln!("{}", self.last.board(self.config.language));
        }
        if was_running
            && let Some(path) = &self.launch.report
            && let Err(error) = crate::storage::write_text(path, &self.last.json(&self.vfg_notice.history))
        {
            self.last.detail = format!("Write performance report: {error}");
            self.last.signal = Signal::Error;
        }
        if was_running && !self.adapters.is_empty() {
            self.refresh_hardware(false);
        }
        self.settings_dialog(false);
        if was_file {
            self.prepare_capture();
        }
        self.labels();
        unsafe {
            let _ = ShowWindow(self.controls.video, SW_HIDE);
            let _ = InvalidateRect(Some(self.controls.video_area), None, true);
        }
        if was_file {
            label(self.window, "Halcyon-Vision");
        }
        self.layout();
    }

    fn update_transport(&mut self, status: &file_playback::Status, seek_target: Option<Duration>) {
        let controls = &self.controls;
        let (button, icon) = match status.phase {
            Phase::Playing => (Text::Pause, 0xe769),
            Phase::Ended => (Text::Replay, 0xe72c),
            _ => (Text::Play, surface::PLAY_ICON),
        };
        let enabled = matches!(status.phase, Phase::Playing | Phase::Paused | Phase::Ended);
        let position = if let Some(target) = seek_target {
            target
        } else if self.scrubbing {
            timeline_position(controls[TIMELINE], status.duration)
        } else {
            let position = status.position();
            set_slider(controls[TIMELINE], timeline_step(position, status.duration));
            position
        };
        let time = if status.duration.is_zero() {
            "–:–– / –:––".to_owned()
        } else {
            format!("{} / {}", time_label(position), time_label(status.duration))
        };
        let previous = self.previous_transport.as_ref();
        if previous.is_none_or(|previous| previous.0 != button) {
            label(controls[PLAY_PAUSE], self.config.language.text(button));
            controls.state(PLAY_PAUSE, false, icon);
            label(controls[FILE_TOGGLE], self.config.language.text(button));
            controls.state(FILE_TOGGLE, false, icon);
        }
        if previous.is_none_or(|previous| previous.1 != time) {
            label(controls[TIME], &time);
        }
        if previous.is_none_or(|previous| previous.2 != enabled) {
            controls.enable(PLAY_PAUSE, enabled);
            controls.enable(FILE_TOGGLE, enabled);
            controls.enable(TIMELINE, enabled);
            controls.enable(SPEED, enabled);
            self.audio_track_labels(Some(status));
        } else if let Some(selected) = status.tracks.selected
            && !combo_open(controls[AUDIO_TRACK])
            && selection(controls[AUDIO_TRACK]) != Some(selected)
        {
            // The decoder owns the committed selection, including failed changes.
            unsafe {
                SendMessageW(controls[AUDIO_TRACK], CB_SETCURSEL, Some(WPARAM(selected)), None);
            }
        }
        self.previous_transport = Some((button, time, enabled));
    }

    fn timeline_changed(&mut self, notification: u32) {
        let Some(file) = &self.file else {
            return;
        };
        let status = file.status();
        if !matches!(status.phase, Phase::Playing | Phase::Paused | Phase::Ended) {
            return;
        }
        let position = timeline_position(self.controls[TIMELINE], status.duration);
        let was_scrubbing = self.scrubbing;
        match notification {
            TB_THUMBTRACK => self.scrubbing = true,
            TB_ENDTRACK if !self.scrubbing => return,
            TB_ENDTRACK | TB_THUMBPOSITION | TB_LINEUP | TB_LINEDOWN | TB_PAGEUP | TB_PAGEDOWN | TB_TOP | TB_BOTTOM => {
                self.scrubbing = false;
                file.seek(position);
            }
            _ => return,
        }
        self.update_transport(&status, Some(position));
        if was_scrubbing != self.scrubbing && self.fullscreen.as_ref().is_some_and(|full| full.cursor_hidden) {
            self.layout();
        }
    }

    fn update_fullscreen_ui(&mut self, now: Instant, pointer: Option<POINT>) {
        let Some(full) = &mut self.fullscreen else { return };
        let inspecting_warning = self.overlays.marker_visible()
            && pointer.is_some_and(|p| {
                let mut r = RECT::default();
                unsafe { GetWindowRect(self.controls[RATE_WARNING], &mut r) }.is_ok()
                    && (r.left..r.right).contains(&p.x)
                    && (r.top..r.bottom).contains(&p.y)
            });
        if inspecting_warning || (pointer.is_some() && pointer != full.last_pointer) || combo_open(self.controls[SPEED])
        {
            full.last_pointer = pointer;
            full.last_motion = now;
        }
        let hidden = now.saturating_duration_since(full.last_motion) >= FULLSCREEN_TIMEOUT;
        let cursor_changed = hidden != full.cursor_hidden;
        full.cursor_hidden = hidden;
        let hint_expired = full.hint_until.is_some_and(|deadline| now >= deadline);
        if hint_expired {
            full.hint_until = None;
        }
        if cursor_changed && pointer_over(self.window).is_some() {
            set_player_cursor(hidden);
        }
        if hint_expired || (cursor_changed && (self.file.is_some() || self.recording_available()) && !self.scrubbing) {
            self.layout();
        }
        if hint_expired || cursor_changed {
            self.update_timer();
        }
    }

    fn update_timer(&mut self) {
        let needed = self.record.timer()
            || self.worker.is_some()
            || self.pairing.is_some()
            || self.end_at.is_some()
            || self.rtx_probe.is_some()
            || self.fullscreen.as_ref().map_or(self.meters_open || self.page == DASH_PAGE, |full| {
                !full.cursor_hidden || full.hint_until.is_some()
            });
        if needed != self.timer_active {
            unsafe {
                if needed {
                    self.timer_active = SetTimer(Some(self.window), 1, 100, None) != 0;
                } else {
                    let _ = KillTimer(Some(self.window), 1);
                    self.timer_active = false;
                }
            }
        }
    }

    fn tick(&mut self) {
        self.poll_remote();
        // Reproduce a windowed / fullscreen / windowed trace without
        // a second application's overlay changing flip eligibility.
        if let Some((start, end)) = self.launch.fullscreen_range
            && let Some(simulation) = self.launch.simulation
            && let Some(stop) = self.end_at
        {
            let elapsed = Duration::from_secs(simulation.seconds.into())
                .saturating_sub(stop.saturating_duration_since(Instant::now()));
            if elapsed.as_secs() >= u64::from(start) {
                let full = elapsed.as_secs() < u64::from(end);
                if !full {
                    self.launch.fullscreen_range = None;
                } else {
                    self.launch.fullscreen_range = Some((end, end));
                }
                if full != self.fullscreen.is_some() {
                    self.toggle_fullscreen();
                }
            }
        }
        if self.fullscreen.is_some() {
            self.update_fullscreen_ui(Instant::now(), pointer_over(self.window));
        }
        // Keep the worker, recording clock and audio sync alive during renegotiation.
        self.check_embedded_audio();
        if !self.embedded_audio_recovery.pending()
            && let Some((due, attempts)) = self.capture.as_ref().and_then(Capture::startup_retry)
        {
            if Instant::now() >= due {
                self.reopen_attempt(attempts);
            }
        } else {
            self.update_card();
        }
        self.finish_rtx_probe();
        self.update_timer();
        if self.end_at.is_some_and(|end| Instant::now() >= end) {
            self.end_at = None;
            self.finish_record(true);
            self.stop();
            unsafe {
                let _ = PostMessageW(Some(self.window), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        if let Some(worker) = &self.worker {
            let mut snapshot = worker.stats.lock().unwrap().clone();
            if snapshot.adapter_fallback && snapshot.adapter_id != 0 && self.last.adapter_id != snapshot.adapter_id {
                self.adapters = crate::gpu::adapters();
                self.activate_adapter(snapshot.adapter_id);
                let settings = self.worker_settings();
                if let Some(worker) = self.worker.as_mut() {
                    worker.adopt_adapter(settings);
                }
            }
            snapshot.fallbacks.merge(&self.last.fallbacks);
            if let Some(sync) = &self.audio_sync {
                snapshot.audio = Some(sync.snapshot());
            }
            snapshot.collect_fallbacks();
            let log = &mut snapshot.fallbacks;
            use crate::fallbacks::Reason;
            if self.rtx_probe.is_some() && (self.config.video.hdr || self.config.video.upscaler == Upscaler::Vsr) {
                log.note(Reason::VsrProbe);
            }
            if snapshot.source.is_some_and(|s| s.is_hdr())
                && (self.config.video.hdr || self.config.video.upscaler != Upscaler::Off)
            {
                log.note(Reason::NativeHdr);
            }
            if self.config.generation_enabled && !self.features.supports(self.config.backend) {
                log.note(Reason::Backend);
            }
            if self.config.neural_rendering
                && (self.nr_editions == 0
                    || self.config.nr_edition.for_adapter(self.nr_editions) != self.config.nr_edition)
            {
                log.note(Reason::NrEdition);
            }
            if self.config.video.upscaler == Upscaler::Ngu && !self.ngu_imported {
                log.note(Reason::Ngu);
            }
            if self.capture.is_some()
                && self.audio.is_some()
                && self.capture.as_ref().and_then(Capture::embedded_audio).is_none()
                && self.device_id().is_some_and(|id| self.capture_preferences.get(id).audio == AudioChoice::Auto)
            {
                log.note(Reason::AudioSource);
            }
            let format_changed = snapshot.source != self.last.source;
            let backend_changed = snapshot.backend_error != self.last.backend_error
                || snapshot.nr_model != self.last.nr_model
                || snapshot.reflex.details.state() != self.last.reflex.details.state()
                || snapshot.nr_error != self.last.nr_error
                || snapshot.flow_error != self.last.flow_error
                || snapshot.flow_active != self.last.flow_active
                || snapshot.rtx_video.vsr_error != self.last.rtx_video.vsr_error
                || snapshot.rtx_video.hdr_error != self.last.rtx_video.hdr_error;
            let changed_gpu = self.last.adapter_id != snapshot.adapter_id || self.last.signal != snapshot.signal;
            self.last = snapshot;
            if changed_gpu {
                self.settings_dialog(false);
            }
            let restored = self.reconcile_nr_model();
            if format_changed || backend_changed || restored {
                self.labels();
                self.layout();
            }
        }
        self.record_tick();
        let file_status = self.file.as_ref().map(file_playback::Playback::status);
        if let Some(status) = &file_status {
            self.update_transport(status, None);
        }
        let lang = self.config.language;
        let playing = self.worker.is_some()
            && self.last.signal == Signal::Live
            && file_status.as_ref().is_none_or(|s| s.phase == Phase::Playing);
        self.update_output(Instant::now(), playing);
        self.update_meters();
        let status = if let Some(Phase::Failed(error)) = file_status.as_ref().map(|status| &status.phase) {
            format!("{} · {error}", lang.text(Text::VideoUnavailable))
        } else if self.last.signal == Signal::Error || self.user_error {
            if self.last.detail.is_empty() { lang.text(Text::Busy).to_string() } else { self.last.detail.clone() }
        } else if self.worker.is_none() {
            String::new()
        } else if self.last.signal == Signal::Lost {
            lang.text(Text::NoSignal).to_string()
        } else if let Some(format) = self.last.source {
            let source = file_status.as_ref().and_then(|s| s.source_hdr).or(match format.transfer {
                Transfer::Pq => Some("HDR10"),
                Transfer::Hlg => Some("HLG"),
                Transfer::Sdr => None,
            });
            let hdr = match (source, self.last.rtx_video.output_hdr) {
                (Some("HDR10"), true) => "HDR10".to_owned(),
                (None, true) => "SDR → RTX HDR".to_owned(),
                (Some(source @ "Dolby Vision · HDR10"), true) => source.to_owned(),
                (Some(source), true) => format!("{source} → HDR10"),
                (Some(source), false) => format!("{source} → SDR"),
                (None, false) => "SDR".to_owned(),
            };
            let suffix = match &self.capture {
                Some(c) if c.rate_fallback => lang.text(Text::RateFallback),
                Some(c) if c.auto && format.is_hdr() => lang.text(Text::HdrFallback),
                _ => "",
            };
            format!(
                "{} × {}   ·   {}   ·   {}   ·   {hdr}{suffix}",
                format.width,
                format.height,
                format.pixel.label(),
                self.source_rate(format.rate)
            )
        } else {
            String::new()
        };
        if status != self.previous_status {
            label(self.controls[STATUS], &status);
            self.controls.state(STATUS, self.worker.is_some() && self.last.signal == Signal::Live, 0);
            self.previous_status = status;
            self.layout();
        }
    }

    fn source_rate(&self, rate: Rate) -> String {
        let lang = self.config.language;
        if self.file.is_some() || self.stream.is_some() {
            format!("{} FPS", lang.fps(rate.fps()))
        } else {
            format!("{} Hz", lang.decimal(rate.fps()))
        }
    }

    fn update_output(&mut self, now: Instant, playing: bool) {
        let target = self.worker_settings().for_signal(self.native_hdr());
        let was_limited = self.vfg_notice.limited();
        let was_visible = self.vfg_notice.visible();
        let toast_changed = self.vfg_notice.update(now, playing && !self.scrubbing, target, &self.last);
        let limited = self.vfg_notice.limited();
        if limited && !was_limited {
            self.last.fallbacks.note(crate::fallbacks::Reason::Shortfall);
        }
        if let Some(trace) = &self.trace {
            if was_visible != self.vfg_notice.visible() {
                trace.record(
                    if self.vfg_notice.visible() { "vfg_slow_notice" } else { "limit_notice_hidden" },
                    crate::audio::qpc_now(),
                    self.last.unique,
                    None,
                    self.last.generated,
                );
            }
            if limited != was_limited {
                trace.record(
                    if limited { "limit_indicator_on" } else { "limit_indicator_off" },
                    crate::audio::qpc_now(),
                    self.last.unique,
                    None,
                    self.last.generated,
                );
            }
        }
        let (fps, low, estimated) = self.last.ui_output(playing && !self.scrubbing);
        self.dashboard.get_mut().observe_output(now, self.last.output_epoch, fps, low, estimated);
        let lang = self.config.language;
        let fps = fps.map(|value| lang.fps(value));
        let low = low.map(|value| lang.fps(value));
        let reading = fps.as_ref().map(|fps| match &low {
            Some(low) => format!("{fps}FPS/{low}FPS"),
            None => format!("{fps}FPS/—"),
        });
        let rates = format!("{} FPS   ·   1% Low {}", fps.as_deref().unwrap_or("—"), low.as_deref().unwrap_or("—"));
        let mut layout = toast_changed || limited != was_limited;
        if self.fps_text != reading {
            let enabled = self.config.fps_position != FpsPosition::Off;
            layout |= enabled && self.fps_text.is_some() != reading.is_some();
            self.fps_text = reading;
            if enabled
                && !layout
                && let Some(text) = &self.fps_text
            {
                label(self.controls[FPS_OVERLAY], text);
                self.controls.overlay(FPS_OVERLAY, 255);
            }
        }
        if rates != self.output_rates {
            // Don't let the dashboard throttle leave the old low beside a new header reading.
            self.dashboard.get_mut().drawn = None;
            let field = self.controls[OUTPUT_RATES];
            if (limited || self.overlays.marker_visible()) && self.fullscreen.is_none() {
                layout |= surface::measure(field, &rates) != surface::measure(field, &self.output_rates);
            }
            label(field, &rates);
            self.output_rates = rates;
        }
        if layout {
            self.layout();
        }
    }

    fn reconcile_nr_model(&mut self) -> bool {
        let edition = self.config.nr_edition.for_adapter(self.nr_editions);
        if self.last.nr_fallback.is_some_and(|f| f.apply(&mut self.config, edition)) {
            self.persist(false);
            return true;
        }
        false
    }

    fn apply_theme(&self) {
        self.controls.theme(self.config, self.layout_dpi.max(72));
    }

    fn change_interface(&mut self, message: u32, option: usize) {
        match message {
            WM_APPEARANCE => {
                let Some(&mode) = Appearance::ALL.get(option) else { return };
                if self.config.appearance == mode {
                    return;
                }
                self.config.appearance = mode;
            }
            WM_COLOR_THEME => {
                let Some(&theme) = Theme::ALL.get(option) else { return };
                if self.config.theme == theme {
                    return;
                }
                self.config.theme = theme;
            }
            _ => return,
        }
        self.apply_theme();
        self.persist(false);
    }

    fn input(&self) -> Option<&Input> {
        self.inputs.get(selection(self.controls[INPUT])?)
    }

    fn preferred_input(&self) -> usize {
        let saved = self.capture_preferences.selected.as_deref();
        self.inputs.iter().position(|input| Some(input.id.as_str()) == saved).unwrap_or(0)
    }

    fn device_id(&self) -> Option<&str> {
        if self.launch.simulation.is_some() {
            Some(SIMULATED_DEVICE)
        } else {
            self.input().map(|input| input.id.as_str())
        }
    }

    fn capture_settings(&mut self) {
        if self.file.is_some() {
            return;
        }
        let Some(id) = self.device_id().map(str::to_owned) else { return };
        let simulation = self.launch.simulation.is_some();
        let Some(panel) = &self.capture_panel else {
            return;
        };
        let original = self.capture_preferences.get(&id);
        let language = self.config.language;
        let settings = panel.committed(self.window, &original);
        if settings == original {
            return;
        }
        self.capture_preferences.set(id.clone(), settings);
        if self.worker.is_some() {
            self.stop();
            self.start();
            if self.worker.is_none() {
                self.capture_preferences.set(id, original);
                self.start();
                dialog::notice(self.window, language, Text::Busy, language.text(Text::CaptureChanged));
                return;
            }
        }
        if !simulation && let Err(error) = self.capture_preferences.save() {
            self.save_error(error);
        }
        self.tick();
    }

    fn toggle_fullscreen(&mut self) {
        unsafe {
            let rect = if let Some(full) = self.fullscreen.take() {
                if full.cursor_hidden && pointer_over(self.window).is_some() {
                    set_player_cursor(false);
                }
                SetWindowLongW(self.window, GWL_STYLE, full.window_style);
                full.window_rect
            } else {
                let Some(screen) = monitor_rect(self.window) else { return };
                let mut rect = RECT::default();
                let _ = GetWindowRect(self.window, &mut rect);
                let style = GetWindowLongW(self.window, GWL_STYLE);
                self.fullscreen = Some(Fullscreen::new(style, rect));
                SetWindowLongW(self.window, GWL_STYLE, (WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN).0 as i32);
                screen
            };
            let _ = SetWindowPos(
                self.window,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.sync_dashboard();
        self.update_timer();
        self.layout();
    }
}

fn time_label(position: Duration) -> String {
    let seconds = position.as_secs();
    if seconds < 3600 {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    } else {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    }
}

fn timeline_step(position: Duration, duration: Duration) -> i32 {
    (position.min(duration).as_nanos() * TIMELINE_STEPS as u128 / duration.as_nanos().max(1)) as i32
}

fn timeline_position(control: HWND, duration: Duration) -> Duration {
    let step = unsafe { SendMessageW(control, TBM_GETPOS, None, None) }.0.clamp(0, TIMELINE_STEPS as isize) as u128;
    let nanos = duration.as_nanos() * step / TIMELINE_STEPS as u128;
    Duration::new((nanos / 1_000_000_000) as u64, (nanos % 1_000_000_000) as u32)
}

fn set_slider(window: HWND, value: i32) {
    unsafe {
        if SendMessageW(window, TBM_GETPOS, None, None).0 != value as isize {
            // The subclass invalidates the slider for its next buffered paint.
            SendMessageW(window, TBM_SETPOS, Some(WPARAM(0)), Some(LPARAM(value as isize)));
        }
    }
}

fn text_matches(window: HWND, text: &[u16]) -> bool {
    unsafe {
        if GetWindowTextLengthW(window) as usize + 1 != text.len() {
            return false;
        }
        let mut current = vec![0; text.len()];
        GetWindowTextW(window, &mut current);
        current == text
    }
}

fn label(window: HWND, text: &str) {
    let text = wide(text);
    if !text_matches(window, &text) {
        unsafe {
            let _ = SetWindowTextW(window, PCWSTR(text.as_ptr()));
        }
    }
}

fn number_field(edit: usize) -> Option<(Text, usize, (i32, i32))> {
    FIELDS.into_iter().chain(NR_FIELDS).chain(SHARP_FIELDS).find(|(_, bar, _)| edit == bar + 1)
}

pub(crate) fn selection(window: HWND) -> Option<usize> {
    let selected = unsafe { SendMessageW(window, CB_GETCURSEL, None, None).0 };
    usize::try_from(selected).ok()
}

fn combo_open(window: HWND) -> bool {
    unsafe { SendMessageW(window, CB_GETDROPPEDSTATE, None, None).0 != 0 }
}

pub(crate) fn combo(window: HWND, labels: &[&str], selected: usize) {
    unsafe {
        let unchanged = SendMessageW(window, CB_GETCOUNT, None, None).0 == labels.len() as isize
            && labels.iter().enumerate().all(|(i, label)| {
                let index = Some(WPARAM(i));
                let len = SendMessageW(window, CB_GETLBTEXTLEN, index, None).0;
                if len < 0 {
                    return false;
                }
                let mut buf = vec![0u16; len as usize + 1];
                let n = SendMessageW(window, CB_GETLBTEXT, index, Some(LPARAM(buf.as_mut_ptr() as isize))).0;
                n >= 0 && buf[..n as usize].iter().copied().eq(label.encode_utf16())
            });
        if unchanged {
            if selection(window) != Some(selected) {
                SendMessageW(window, CB_SETCURSEL, Some(WPARAM(selected)), None);
            }
            return;
        }
        // WM_SETREDRAW(TRUE) also sets WS_VISIBLE. Never use it for a hidden page.
        let visible = GetWindowLongW(window, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0;
        if visible {
            SendMessageW(window, WM_SETREDRAW, Some(WPARAM(0)), None);
        }
        SendMessageW(window, CB_RESETCONTENT, None, None);
        for label in labels {
            let text = wide(label);
            SendMessageW(window, CB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
        }
        SendMessageW(window, CB_SETCURSEL, Some(WPARAM(selected)), None);
        let width = labels.iter().map(|text| surface::measure(window, text)).max().unwrap_or(0);
        SendMessageW(window, CB_SETDROPPEDWIDTH, Some(WPARAM((width + 52) as usize)), None);
        if visible {
            SendMessageW(window, WM_SETREDRAW, Some(WPARAM(1)), None);
            let _ = InvalidateRect(Some(window), None, false);
        }
    }
}

fn position(window: HWND, x: i32, y: i32, width: i32, height: i32) {
    unsafe {
        let _ = SetWindowPos(window, None, x, y, width.max(0), height.max(0), SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

unsafe extern "system" fn video_window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn register_video_windows(instance: HINSTANCE) -> Result<(), String> {
    unsafe {
        let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
        // The panel paints the letterbox. Its child belongs to the flip swap chain.
        for (name, brush) in [(VIDEO_AREA_CLASS, black), (PREVIEW_CLASS, HBRUSH::default())] {
            let class = WNDCLASSW {
                lpfnWndProc: Some(video_window_proc),
                hInstance: instance,
                hbrBackground: brush,
                lpszClassName: name,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(windows_core::Error::from_thread().to_string());
            }
        }
    }
    Ok(())
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if message == WM_NCCREATE {
            let creation = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, creation.lpCreateParams as isize);
        }
        if message == WM_GETMINMAXINFO {
            let dpi = GetDpiForWindow(hwnd).max(96);
            let info = &mut *(lparam.0 as *mut MINMAXINFO);
            let mut r = RECT {
                right: layout::MIN_WIDTH * dpi as i32 / 96,
                bottom: layout::MIN_HEIGHT * dpi as i32 / 96,
                ..Default::default()
            };
            let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(
                &mut r,
                WS_OVERLAPPEDWINDOW,
                false,
                WINDOW_EX_STYLE(0),
                dpi,
            );
            info.ptMinTrackSize.x = r.right - r.left;
            info.ptMinTrackSize.y = r.bottom - r.top;
            return LRESULT(0);
        }
        if message == WM_DESTROY {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
        let Some(state) = pointer.as_ref() else { return DefWindowProcW(hwnd, message, wparam, lparam) };
        if message == WM_POWERBROADCAST {
            // A modal dialog can hold the App borrow while Windows sends this.
            if state.display.borrow_mut().resumed(wparam.0 as u32, lparam) {
                state.audio_wake_pending.set(true);
            }
            return LRESULT(1);
        }
        if let Ok(mut app) = state.app.try_borrow_mut()
            && let Some(app) = app.as_mut()
        {
            if state.audio_wake_pending.replace(false) {
                app.resume_capture_audio();
            }
            match message {
                WM_CLOSE => {
                    if app.fullscreen.as_ref().is_some_and(|full| full.cursor_hidden) && pointer_over(hwnd).is_some() {
                        set_player_cursor(false);
                    }
                    app.finish_record(true);
                    app.stop();
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                WM_COMMAND => {
                    app.change(wparam.0 & 0xffff, (wparam.0 >> 16) & 0xffff);
                    return LRESULT(0);
                }
                WM_RECORD_SETTING => {
                    if lparam.0 != 0 && GetPropW(hwnd, w!("Halcyon.Settings")).0 as isize == lparam.0 {
                        app.recording_change(HWND(lparam.0 as *mut _), wparam.0 as i32);
                    }
                    return LRESULT(0);
                }
                WM_COMPUTE_GPU | WM_RESTORE_DEFAULTS | WM_APPEARANCE | WM_COLOR_THEME | WM_HSCROLL
                    if app.record.active() =>
                {
                    return LRESULT(0);
                }
                WM_COMPUTE_GPU => {
                    if lparam.0 != 0 && GetPropW(hwnd, w!("Halcyon.Settings")).0 as isize == lparam.0 {
                        app.change_gpu(wparam.0);
                    }
                    return LRESULT(0);
                }
                WM_APPEARANCE | WM_COLOR_THEME => {
                    if lparam.0 != 0 && GetPropW(hwnd, w!("Halcyon.Settings")).0 as isize == lparam.0 {
                        app.change_interface(message, wparam.0);
                    }
                    return LRESULT(0);
                }
                WM_RESTORE_DEFAULTS => {
                    if lparam.0 != 0
                        && GetPropW(hwnd, w!("Halcyon.Settings")).0 as isize == lparam.0
                        && dialog::confirm_reset(hwnd, app.config.language)
                        && let Err(error) = app.restore_defaults()
                    {
                        app.save_error(error);
                    }
                    return LRESULT(0);
                }
                WM_REFRESH_LANGUAGE => {
                    let menu = app.controls[LANGUAGE];
                    if !combo_open(menu) {
                        let index = app.config.language.menu_index();
                        if selection(menu) != Some(index) {
                            SendMessageW(menu, CB_SETCURSEL, Some(WPARAM(index)), None);
                        }
                        let _ = InvalidateRect(Some(menu), None, false);
                    }
                    return LRESULT(0);
                }
                WM_HSCROLL => {
                    app.slider(HWND(lparam.0 as *mut c_void), (wparam.0 & 0xffff) as u32);
                    return LRESULT(0);
                }
                WM_SIZE => {
                    app.layout();
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == overlays::TIMER => {
                    app.animate_overlays(Instant::now());
                    return LRESULT(0);
                }
                WM_TIMER => {
                    app.tick();
                    return LRESULT(0);
                }
                WM_SETCURSOR if lparam.0 as u16 == HTCLIENT as u16 => {
                    if let Some(full) = &app.fullscreen {
                        set_player_cursor(full.cursor_hidden);
                        return LRESULT(1);
                    }
                }
                WM_THEMECHANGED | WM_SETTINGCHANGE | WM_SYSCOLORCHANGE => {
                    app.apply_theme();
                    app.display_changed();
                    return LRESULT(0);
                }
                WM_DEVICECHANGE if !GetPropW(hwnd, w!("Halcyon.Settings")).0.is_null() => {
                    // Keep an active worker pinned, even if a dock or eGPU
                    // changes DXGI's preferred order while settings are open.
                    app.refresh_hardware(true);
                    app.settings_dialog(false);
                }
                WM_EXITSIZEMOVE | WM_DISPLAYCHANGE => {
                    if message == WM_DISPLAYCHANGE
                        && let Some(worker) = &app.worker
                    {
                        worker.send(Command::DisplayChanged);
                    }
                    app.display_changed();
                    if app.config.fps_position != FpsPosition::Off && app.fullscreen.is_none() {
                        app.layout();
                    }
                }
                WM_DPICHANGED => {
                    app.layout_dpi = 0;
                    let rect = &*(lparam.0 as *const RECT);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    app.layout();
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

fn dispatch_ui_message(window: HWND, message: &MSG) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SetFocus, VIRTUAL_KEY, VK_DOWN, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
    };

    unsafe {
        if message.message == WM_KEYDOWN
            && message.wParam.0 == VK_RETURN.0 as usize
            && message.hwnd == GetFocus()
            && GetParent(message.hwnd).ok() == Some(window)
            && number_field(GetDlgCtrlID(message.hwnd) as usize).is_some()
        {
            let _ = SetFocus(Some(window));
            return;
        }
        // Set cues before dialog navigation or a native control takes focus.
        // A click on the background (including the nested preview) also ends editing.
        let cues = match message.message {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                let target = message.hwnd;
                if message.message == WM_LBUTTONDOWN
                    && GetAncestor(target, GA_ROOT) == window
                    && GetWindowLongW(target, GWL_STYLE) as u32 & WS_TABSTOP.0 == 0
                    && IsChild(window, GetFocus()).as_bool()
                {
                    let _ = SetFocus(Some(window));
                }
                Some(UIS_SET)
            }
            WM_KEYDOWN
                if matches!(
                    VIRTUAL_KEY(message.wParam.0 as u16),
                    VK_TAB | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_SPACE
                ) =>
            {
                Some(UIS_CLEAR)
            }
            _ => None,
        };
        if let Some(action) = cues {
            SendMessageW(window, WM_CHANGEUISTATE, Some(WPARAM((action | UISF_HIDEFOCUS << 16) as usize)), None);
        }
        if !IsDialogMessageW(window, message).as_bool() {
            let _ = TranslateMessage(message);
            DispatchMessageW(message);
        }
    }
}

pub(crate) fn run(started: Instant) -> Result<(), String> {
    let mut launch = Launch::read()?;
    // Resolve the input before anchoring SDK working files to the executable.
    let file = launch.file.take().map(std::path::absolute).transpose().map_err(|e| e.to_string())?;
    let simulated = launch.simulation.is_some();
    crate::storage::init(simulated).map_err(|e| {
        format!("{}\n{}\n{e}", Language::system().text(Text::SaveFailed), crate::storage::data().display())
    })?;
    for path in [&mut launch.trace, &mut launch.report] {
        *path = path.take().map(crate::storage::output).transpose().map_err(|e| e.to_string())?;
    }
    if launch.trace.is_some() && launch.trace == launch.report {
        return Err("Use separate trace and report paths.".into());
    }
    let fullscreen = launch.fullscreen;
    let activate = !simulated || launch.foreground;
    let state = WindowState::default();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(None).map_err(|error| error.to_string())?.into();
        register_video_windows(instance)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).map_err(|error| error.to_string())?,
            hbrBackground: HBRUSH::default(),
            lpszClassName: w!("HalcyonWindow"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem() as i32;
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(ptr::from_mut(&mut work).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let width = (1280 * dpi / 96).min((work.right - work.left).max(layout::MIN_WIDTH));
        let height = (800 * dpi / 96).min((work.bottom - work.top).max(layout::MIN_HEIGHT));
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            w!("Halcyon-Vision"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width,
            height,
            None,
            None,
            Some(instance),
            Some(ptr::from_ref(&state).cast()),
        )
        .map_err(|error| error.to_string())?;
        *state.app.borrow_mut() = Some(App::new(window, launch, started)?);
        let _display_notifications = crate::power::watch_display(window).ok();
        let _ = ShowWindow(window, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if let Some(file) = file {
            state.app.borrow_mut().as_mut().unwrap().start_file(file);
        } else if simulated {
            let mut state = state.app.borrow_mut();
            let app = state.as_mut().unwrap();
            if fullscreen {
                app.toggle_fullscreen();
            }
            app.start();
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if dialog::hal_ui_settings_message(window, &message) != 0 {
                continue;
            }
            // Include messages addressed to the nested D3D viewport and trackbar.
            // Check screen coordinates so moving a child under a stationary cursor
            // does not immediately bring the hidden transport back.
            if message.message == WM_MOUSEMOVE
                && let Ok(mut state) = state.app.try_borrow_mut()
                && let Some(app) = state.as_mut()
                && app.fullscreen.is_some()
                && GetAncestor(message.hwnd, GA_ROOT) == window
            {
                let mut point = POINT { x: message.lParam.0 as i16 as i32, y: (message.lParam.0 >> 16) as i16 as i32 };
                if windows::Win32::Graphics::Gdi::ClientToScreen(message.hwnd, &mut point).as_bool() {
                    app.update_fullscreen_ui(Instant::now(), Some(point));
                }
            }
            if message.message == WM_KEYDOWN && matches!(message.wParam.0, 0x7a | 0x1b) {
                let mut state = state.app.borrow_mut();
                let app = state.as_mut().unwrap();
                if message.wParam.0 == 0x7a || app.fullscreen.is_some() {
                    app.toggle_fullscreen();
                    continue;
                }
            }
            dispatch_ui_message(window, &message);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_and_sidebar_follow_playback_settings() {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap().into();
            audit::register(instance);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                0,
                0,
                1280,
                800,
                None,
                None,
                Some(instance),
                None,
            )
            .unwrap();
            let config = Settings { quality: 2, multiplier: 4, ..Settings::simulation() };
            let launch = Launch {
                mock_device: true,
                simulation: Some(Simulation::default()),
                settings: Some(config),
                ..Launch::default()
            };
            let mut app = App::new(window, launch, Instant::now()).unwrap();
            audit::supported_device(&mut app);
            app.labels();
            assert_eq!(app.config.video.upscaler, Upscaler::Off);
            assert_eq!(selection(app.controls[UPSCALER]), Some(Upscaler::Off as usize));
            assert_eq!(GetParent(app.controls.video).unwrap(), app.controls.video_area);
            assert_ne!(GetWindowLongW(app.controls.video_area, GWL_STYLE) as u32 & WS_CLIPCHILDREN.0, 0);
            assert_eq!(SendMessageW(app.controls[GENERATION], BM_GETCHECK, None, None).0, 1);
            app.change(GENERATION, BN_CLICKED as usize);
            assert_eq!(SendMessageW(app.controls[GENERATION], BM_GETCHECK, None, None).0, 0);
            assert_eq!(app.config.active_backend(), None);
            assert_eq!((app.config.backend, app.config.quality, app.config.multiplier), (Backend::Vfg, 2, 4));
            app.change(GENERATION, BN_CLICKED as usize);
            assert_eq!(app.config, config);

            app.change(TAB + 1, 0);
            let visible = |control| GetWindowLongW(control, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0;
            assert!(visible(app.controls[VFG_PERFORMANCE]) && enabled(app.controls[VFG_PERFORMANCE]));
            let dedup = app.controls[DEDUP];
            assert!(visible(dedup) && enabled(dedup));
            assert_eq!(SendMessageW(dedup, CB_GETCOUNT, None, None).0, DedupMode::ALL.len() as isize);
            for mode in DedupMode::ALL {
                SendMessageW(dedup, CB_SETCURSEL, Some(WPARAM(mode as usize)), None);
                app.change(DEDUP, CBN_SELCHANGE as usize);
                assert_eq!(app.worker_settings().dedup, mode);
                assert_eq!(selection(dedup), Some(mode as usize));
            }
            app.change(VFG_PERFORMANCE, BN_CLICKED as usize);
            assert!(app.config.vfg_performance);
            assert_eq!(SendMessageW(app.controls[VFG_PERFORMANCE], BM_GETCHECK, None, None).0, 1);
            SendMessageW(app.controls[MULTIPLIER], CB_SETCURSEL, Some(WPARAM(0)), None);
            app.change(MULTIPLIER, CBN_SELCHANGE as usize);
            assert!(enabled(app.controls[VFG_PERFORMANCE]));
            assert_eq!(SendMessageW(app.controls[VFG_PERFORMANCE], BM_GETCHECK, None, None).0, 1);
            SendMessageW(app.controls[MULTIPLIER], CB_SETCURSEL, Some(WPARAM(1)), None);
            app.change(MULTIPLIER, CBN_SELCHANGE as usize);
            assert_eq!(SendMessageW(app.controls[VFG_PERFORMANCE], BM_GETCHECK, None, None).0, 1);
            SendMessageW(app.controls[BACKEND], CB_SETCURSEL, Some(WPARAM(1)), None);
            app.change(BACKEND, CBN_SELCHANGE as usize);
            assert_eq!(app.config.backend, Backend::Xess);
            assert!(!enabled(app.controls[VFG_PERFORMANCE]));
            assert!(visible(app.controls[BACKEND]));
            assert!(visible(app.controls[MOTION]) && enabled(app.controls[MOTION]) && !visible(app.controls[FLOW]));
            assert!(visible(app.controls[QUALITY]) && !enabled(app.controls[QUALITY]));
            app.change(TAB + FLOW_PAGE, 0);
            assert!(!visible(app.controls[MOTION]));
            for id in [FLOW, FLOW_PRESET, FLOW_SCALE, FLOW_OVERLAY] {
                assert!(visible(app.controls[id]) && enabled(app.controls[id]));
            }
            assert!(!visible(app.controls[BACKEND]));
            let choose = |app: &mut App, id, index| {
                SendMessageW(app.controls[id], CB_SETCURSEL, Some(WPARAM(index)), None);
                app.change(id, CBN_SELCHANGE as usize);
            };
            app.change(FLOW_OVERLAY, BN_CLICKED as usize);
            assert!(app.worker_settings().flow_overlay);
            app.change(TAB + NR_PAGE, 0);
            assert!(visible(app.controls[NR]) && !visible(app.controls[FLOW_OVERLAY]));
            assert!(!enabled(app.controls[NR_SCALE]));
            let adapter_editions = app.nr_editions;
            app.nr_editions = NrEdition::Compatible as u32;
            app.labels();
            let edition = app.controls[NR];
            assert_eq!(SendMessageW(edition, CB_GETCOUNT, None, None).0, 2);
            assert_eq!(selection(edition), Some(1));
            assert_eq!(SendMessageW(edition, CB_SETCURSEL, Some(WPARAM(0)), None).0, -1);
            SendMessageW(edition, WM_KEYDOWN, Some(WPARAM(0x24)), None); // Home
            assert_eq!(selection(edition), Some(1));
            assert_eq!(app.worker_settings().nr_edition, NrEdition::Compatible);
            app.change(NR_ENABLE, BN_CLICKED as usize);
            assert!(visible(app.controls[NR_PRESET_A]) && enabled(app.controls[NR_PRESET_B]));
            assert_eq!(app.worker_settings().nr_model().preset, NrPreset::B);
            app.change(NR_PRESET_A, BN_CLICKED as usize);
            assert_eq!(app.worker_settings().nr_model().preset, NrPreset::A);
            assert_eq!(app.config.model_for(NrEdition::Official).preset, NrPreset::B);
            let requested = app.worker_settings().nr_model();
            app.last.nr_fallback = Some(crate::settings::NrFallback {
                requested,
                restored: crate::settings::NrModel { preset: NrPreset::B, ..requested },
                revision: app.config.nr_revision,
            });
            assert!(app.reconcile_nr_model());
            app.labels();
            assert_eq!(SendMessageW(app.controls[NR_PRESET_B], BM_GETCHECK, None, None).0, 1);
            app.change(NR_PRESET_A, BN_CLICKED as usize);
            assert!(!app.reconcile_nr_model());
            app.last.nr_fallback = None;
            choose(&mut app, NR_MOTION, 0);
            assert!(!app.worker_settings().nr_flow);
            choose(&mut app, NR_MOTION, 1);
            assert!(app.worker_settings().nr_flow && !app.config.flow.enabled);
            choose(&mut app, NR_SCALE, 1);
            assert!(enabled(app.controls[NR_SCALE]) && app.worker_settings().neural_rendering);
            assert_eq!(app.worker_settings().nr_scale, 75);
            choose(&mut app, NR_SCALE, 0);
            for (i, style) in NrStyle::ALL.into_iter().enumerate() {
                choose(&mut app, NR_STYLE, i);
                assert_eq!(app.worker_settings().nr_tuning.style, style);
            }
            for ((_, id, _), value) in NR_FIELDS.into_iter().zip([25, 0, 65, 30]) {
                assert!(visible(app.controls[id]) && enabled(app.controls[id]));
                set_slider(app.controls[id], value);
                app.slider(app.controls[id], TB_THUMBTRACK);
                assert_eq!(app.worker_settings().nr_tuning.intensity, if id == NR_INTENSITY { 100 } else { 25 });
                app.slider(app.controls[id], TB_ENDTRACK);
            }
            choose(&mut app, NR_STYLE, 1);
            app.change(NR_MASK, BN_CLICKED as usize);
            assert!(!enabled(app.controls[NR_SKIN]) && !enabled(app.controls[NR_SKIN + 1]));
            assert_eq!(
                app.worker_settings().nr_tuning,
                NrTuning {
                    style: NrStyle::Natural,
                    intensity: 25,
                    local_tone: 0,
                    local_structure: 65,
                    skin_structure: 30,
                    auto_skin_mask: false
                }
            );
            app.change(NR_MASK, BN_CLICKED as usize);
            assert!(enabled(app.controls[NR_SKIN]));
            for edition in NrEdition::ALL {
                app.last.nr_model = Some(app.config.model_for(edition));
                app.labels();
                assert_eq!(GetWindowTextLengthW(app.controls[HINT]), 0);
            }
            app.last.nr_model = None;
            app.config.nr_tuning = NrTuning::default();
            app.nr_editions = NrEdition::Official as u32 | NrEdition::Compatible as u32;
            app.labels();
            for (i, expected) in NrEdition::ALL.into_iter().enumerate().rev() {
                choose(&mut app, NR, i);
                assert_eq!(app.worker_settings().nr_edition, expected);
                assert_eq!(
                    app.worker_settings().nr_model().preset,
                    if expected == NrEdition::Official { NrPreset::B } else { NrPreset::A }
                );
            }
            app.change(NR_PRESET_A, BN_CLICKED as usize);
            choose(&mut app, NR, 1);
            app.change(NR_PRESET_B, BN_CLICKED as usize);
            choose(&mut app, NR, 0);
            assert_eq!(app.worker_settings().nr_model().preset, NrPreset::A);
            app.change(NR_ENABLE, BN_CLICKED as usize);
            app.nr_editions = 0;
            app.labels();
            assert!(!enabled(edition) && !enabled(app.controls[NR_ENABLE]));
            assert!(!enabled(app.controls[NR_PRESET_A]) && !enabled(app.controls[NR_PRESET_B]));
            app.nr_editions = adapter_editions;
            app.change(TAB + FLOW_PAGE, 0);
            app.change(FLOW_OVERLAY, BN_CLICKED as usize);
            choose(&mut app, FLOW, 2);
            choose(&mut app, FLOW_PRESET, 2);
            choose(&mut app, FLOW_SCALE, 2);
            assert!(!app.config.flow.enabled);
            app.change(TAB + 1, 0);
            choose(&mut app, MOTION, 1);
            assert_eq!(app.config.flow.active(), Some((FlowProvider::Dis, FlowPreset::High, FlowScale::Quarter)));
            app.change(TAB + FLOW_PAGE, 0);
            for (index, scale) in
                [(2, FlowScale::Quarter), (0, FlowScale::Full), (1, FlowScale::Half), (2, FlowScale::Quarter)]
            {
                choose(&mut app, FLOW_SCALE, index);
                for provider in FlowProvider::ALL {
                    choose(&mut app, FLOW, provider.index());
                    assert_eq!(selection(app.controls[FLOW_SCALE]), Some(index));
                    assert_eq!(app.worker_settings().flow.scale, scale);
                    assert_eq!(selection(app.controls[FLOW_PRESET]), Some(app.config.flow.preset() as usize));
                }
            }
            // An empty Win32 selection during a control refresh is not a new preference.
            choose(&mut app, FLOW_SCALE, usize::MAX);
            assert_eq!(selection(app.controls[FLOW_PRESET]), Some(2));
            assert_eq!(selection(app.controls[FLOW_SCALE]), Some(2));
            app.change(TAB + 1, 0);
            choose(&mut app, BACKEND, 0);
            assert!(visible(app.controls[QUALITY]));
            for id in [MOTION, CAPTION + MOTION] {
                assert!(visible(app.controls[id]) && !enabled(app.controls[id]));
            }
            assert_eq!(selection(app.controls[MOTION]), Some(0));
            app.change(MOTION, CBN_SELCHANGE as usize);
            assert!(app.config.flow.enabled);
            assert_eq!(app.worker_settings().flow.active(), None);
            choose(&mut app, BACKEND, 1);
            assert!(enabled(app.controls[MOTION]));
            assert_eq!(selection(app.controls[MOTION]), Some(1));
            assert_eq!(
                app.worker_settings().flow.active(),
                Some((FlowProvider::Dis, FlowPreset::High, FlowScale::Quarter))
            );
            app.change(GENERATION, BN_CLICKED as usize);
            assert!(enabled(app.controls[BACKEND]) && enabled(app.controls[MOTION]));
            assert!(enabled(app.controls[MULTIPLIER]) && !enabled(app.controls[QUALITY]));
            assert!(enabled(app.controls[VSYNC]) && enabled(app.controls[REFLEX]));
            assert_eq!(selection(app.controls[MULTIPLIER]), Some(0));
            assert_eq!(selection(app.controls[MOTION]), Some(1));
            choose(&mut app, MOTION, 0);
            assert!(!app.config.flow.enabled);
            choose(&mut app, MOTION, 1);
            assert!(app.config.flow.enabled && !app.worker_settings().flow.enabled);
            choose(&mut app, BACKEND, 0);
            assert!(enabled(app.controls[MULTIPLIER]) && enabled(app.controls[QUALITY]));
            assert!(!enabled(app.controls[MOTION]));
            choose(&mut app, MULTIPLIER, 1);
            choose(&mut app, QUALITY, 0);
            assert!(enabled(app.controls[VFG_PERFORMANCE]));
            assert_eq!((app.config.multiplier, app.config.quality), (3, 0));
            choose(&mut app, BACKEND, 1);
            assert_eq!(app.worker_settings().active_backend(), None);
            assert_eq!(selection(app.controls[MOTION]), Some(1));
            app.change(GENERATION, BN_CLICKED as usize);
            assert_eq!(app.worker_settings().active_backend(), Some(Backend::Xess));
            choose(&mut app, MULTIPLIER, 2);
            assert_eq!(app.worker_settings().selected_multiplier(), 4);
            assert!(!enabled(app.controls[VFG_PERFORMANCE]));
            assert!(app.worker_settings().flow.enabled && !enabled(app.controls[REFLEX]));
            app.config.flow = config.flow;
            choose(&mut app, BACKEND, 0);
            assert_eq!(selection(app.controls[MULTIPLIER]), Some(1));
            assert_eq!(selection(app.controls[QUALITY]), Some(0));
            assert!(app.config.nr_revision > config.nr_revision);
            let config = Settings {
                multiplier: 3,
                xess_multiplier: 4,
                quality: 0,
                vfg_performance: true,
                nr_presets: [NrPreset::A, NrPreset::B],
                nr_revision: app.config.nr_revision,
                ..config
            };
            assert_eq!(app.config, config);

            let button = app.controls[PERFORMANCE];
            assert!(visible(button) && !visible(app.controls[METERS]));
            assert!(app.gpu_monitor.get().is_none());
            assert_ne!(GetWindowLongW(button, GWL_STYLE) as u32 & WS_TABSTOP.0, 0);
            for (opened, key) in [(true, Text::Collapse), (false, Text::Performance)] {
                app.change(PERFORMANCE, BN_CLICKED as usize);
                assert_eq!(visible(app.controls[METERS]), opened);
                assert_eq!(app.timer_active, opened || app.rtx_probe.is_some());
                assert!(text_matches(button, &wide(app.config.language.text(key))));
                assert_eq!(app.page, 1);
                assert_eq!(app.config, config);
            }
            for id in [STATUS, METERS] {
                assert_eq!(GetWindowLongW(app.controls[id], GWL_STYLE) as u32 & WS_TABSTOP.0, 0);
                app.change(id, BN_CLICKED as usize);
                assert_eq!(app.page, 1);
            }

            assert_eq!(Language::Hans.text(Text::BalancedLatency), "均衡模式");
            assert_eq!(Language::Hans.text(Text::Upscaler), "上采样算法");
            app.change(TAB + SYNC_PAGE, 0);
            let balanced = app.controls[BALANCED];
            assert!(visible(balanced) && enabled(balanced));
            assert_ne!(GetWindowLongW(balanced, GWL_STYLE) as u32 & WS_TABSTOP.0, 0);
            assert_eq!(SendMessageW(balanced, BM_GETCHECK, None, None).0, 1);
            app.change(VSYNC, 0);
            assert_eq!(app.config.display_sync, DisplaySync::Vsync);
            app.change(VRR, 0);
            assert_eq!(app.config.display_sync, DisplaySync::Vrr);
            let before = app.config;
            app.change(BALANCED, BN_CLICKED as usize);
            assert_eq!(app.config, before);
            assert_eq!(SendMessageW(balanced, BM_GETCHECK, None, None).0, 1);
            assert_eq!(SendMessageW(app.controls[VRR], BM_GETCHECK, None, None).0, 1);
            app.change(REFLEX, 0);
            assert_eq!(app.config.reflex, ReflexMode::On);
            app.change(GENERATION, BN_CLICKED as usize);
            assert_eq!(app.config.reflex, ReflexMode::On);
            app.change(TAB, 0);
            assert!(visible(app.controls[RESOLUTION]));
            assert!(enabled(app.controls[RATE]) && enabled(app.controls[FORMAT]));
            SendMessageW(app.controls[RESOLUTION], CB_SETCURSEL, Some(WPARAM(1)), None);
            app.change(RESOLUTION, CBN_SELCHANGE as usize);
            assert!(enabled(app.controls[RATE]) && enabled(app.controls[FORMAT]));
            app.change(CAPTURE_APPLY, 0);
            let mode = app.capture_preferences.get(SIMULATED_DEVICE).mode;
            assert_eq!(mode.resolution, Some((3840, 2160)));
            assert_eq!((mode.rate, mode.pixel), (None, None));
            app.change(TAB + IMAGE_PAGE, 0);
            app.hdr_available = false;
            app.labels();
            let balance = app.controls[WHITE_BALANCE];
            assert!(visible(balance) && enabled(balance));
            assert_eq!(SendMessageW(balance, CB_GETCOUNT, None, None).0, WhiteBalance::ALL.len() as isize);
            assert_eq!(selection(balance), Some(app.config.white_balance.index()));
            for (index, mode) in WhiteBalance::ALL.into_iter().enumerate() {
                SendMessageW(balance, CB_SETCURSEL, Some(WPARAM(index)), None);
                app.change(WHITE_BALANCE, CBN_SELCHANGE as usize);
                assert_eq!(app.worker_settings().white_balance, mode);
                assert_eq!(selection(balance), Some(index));
                assert_eq!(visible(app.controls[BALANCE_STRENGTH]), mode == WhiteBalance::Smart);
                assert_eq!(visible(app.controls[BALANCE_VIEW]), mode == WhiteBalance::Smart);
            }
            assert!(visible(app.controls[HDR]) && !enabled(app.controls[HDR]));
            app.change(HDR, 0);
            assert!(!app.config.video.hdr);
            app.hdr_available = true;
            app.labels();
            app.change(HDR, 0);
            assert!(enabled(app.controls[PEAK]) && enabled(app.controls[PEAK + 1]));
            label(app.controls[PEAK + 1], "4000");
            app.change(PEAK + 1, EN_KILLFOCUS as usize);
            assert_eq!(app.config.video.peak, VideoEnhancement::PEAK.1);
            assert!(!app.config.video.auto_peak);
            app.display_peak = 900;
            app.change(AUTO_PEAK, 0);
            assert!(app.config.video.auto_peak);
            assert_eq!(SendMessageW(app.controls[PEAK], TBM_GETPOS, None, None).0, 900);
            app.change(AUTO_PEAK, 0);
            assert_eq!(SendMessageW(app.controls[PEAK], TBM_GETPOS, None, None).0, 2000);
            SendMessageW(app.controls[CONTRAST], TBM_SETPOS, Some(WPARAM(1)), Some(LPARAM(-12)));
            app.slider(app.controls[CONTRAST], TB_ENDTRACK);
            assert_eq!(app.config.video.contrast, -12);
            let menu = app.controls[UPSCALER];
            let choose = |app: &mut App, mode: Upscaler| {
                SendMessageW(menu, CB_SETCURSEL, Some(WPARAM(mode as usize)), None);
                app.change(UPSCALER, CBN_SELCHANGE as usize);
                for id in [NGU_STATUS, NGU_IMPORT, NGU_MODE, NGU_QUALITY, NGU_PRECISION] {
                    assert_eq!(
                        visible(app.controls[id]),
                        app.config.video.upscaler == Upscaler::Ngu,
                        "Unexpected visibility for {id} after selecting {mode:?}"
                    );
                }
            };
            assert_eq!(SendMessageW(menu, CB_GETCOUNT, None, None).0, 5);
            assert!(!visible(app.controls[NGU_STATUS]) && !visible(app.controls[NGU_IMPORT]));
            assert_eq!(Upscaler::Fsr1.label(app.config.language), "AMD FSR 1.0");
            assert_eq!(Upscaler::Nis.label(app.config.language), "NVIDIA Image Scaling");
            assert_eq!(Upscaler::Ngu.label(app.config.language), "madVR NGU");
            choose(&mut app, Upscaler::Ngu);
            assert_eq!(app.config.video.upscaler, Upscaler::Ngu);
            assert_eq!(app.ngu_imported, crate::ngu::load().is_some());
            assert_eq!(
                app.worker_settings().video.upscaler,
                if app.ngu_imported { Upscaler::Ngu } else { Upscaler::Off }
            );
            for id in [NGU_MODE, NGU_QUALITY, NGU_PRECISION] {
                assert!(visible(app.controls[id]) && enabled(app.controls[id]));
            }
            choose(&mut app, Upscaler::Off);
            app.vsr_available = false;
            app.labels();
            choose(&mut app, Upscaler::Vsr);
            assert_eq!(selection(menu), Some(Upscaler::Off as usize));
            assert_eq!(app.config.video.upscaler, Upscaler::Off);
            assert!(!visible(app.controls[LEVEL]));
            SendMessageW(menu, WM_KEYDOWN, Some(WPARAM(0x28)), None); // Down skips unavailable VSR.
            assert_eq!(selection(menu), Some(Upscaler::Fsr1 as usize));
            SendMessageW(menu, WM_KEYDOWN, Some(WPARAM(0x26)), None);
            assert_eq!(selection(menu), Some(Upscaler::Off as usize));
            choose(&mut app, Upscaler::Nis);
            assert!(visible(app.controls[NIS_SHARP]) && !visible(app.controls[FSR_ATTENUATION]));
            set_slider(app.controls[NIS_SHARP], 47);
            app.slider(app.controls[NIS_SHARP], TB_THUMBTRACK);
            assert_eq!(app.worker_settings().video.nis_sharpness, 47);
            app.slider(app.controls[NIS_SHARP], TB_ENDTRACK);
            assert!(text_matches(app.controls[NIS_SHARP + 1], &wide("47")));
            choose(&mut app, Upscaler::Fsr1);
            assert!(visible(app.controls[FSR_ATTENUATION]) && !visible(app.controls[NIS_SHARP]));
            label(app.controls[FSR_ATTENUATION + 1], "1,234");
            app.change(FSR_ATTENUATION + 1, EN_KILLFOCUS as usize);
            assert_eq!(app.worker_settings().video.fsr_attenuation, 12);
            assert_eq!(SendMessageW(app.controls[FSR_ATTENUATION], TBM_GETPOS, None, None).0, 12);
            assert!(text_matches(app.controls[FSR_ATTENUATION + 1], &wide("1.2")));
            choose(&mut app, Upscaler::Nis);
            assert_eq!(SendMessageW(app.controls[NIS_SHARP], TBM_GETPOS, None, None).0, 47);
            choose(&mut app, Upscaler::Vsr);
            assert_eq!(app.config.video.upscaler, Upscaler::Nis);
            app.vsr_available = true;
            app.high_bitrate_available = true;
            app.labels();
            choose(&mut app, Upscaler::Vsr);
            assert_eq!(app.config.video.upscaler, Upscaler::Vsr);
            assert!(visible(app.controls[VSR_STANDARD]) && visible(app.controls[VSR_HIGH_BITRATE]));
            assert_eq!(SendMessageW(app.controls[VSR_STANDARD], BM_GETCHECK, None, None).0, 1);
            assert!(visible(app.controls[LEVEL]));
            app.change(LEVEL + 3, 0);
            assert_eq!(app.config.video.quality, 4);
            app.change(VSR_HIGH_BITRATE, 0);
            assert_eq!(app.worker_settings().video.vsr_model, VsrModel::HighBitrate);
            assert_eq!(app.config.video.quality, 4);
            assert_eq!(SendMessageW(app.controls[VSR_STANDARD], BM_GETCHECK, None, None).0, 0);
            choose(&mut app, Upscaler::Fsr1);
            assert_eq!(app.config.video.upscaler, Upscaler::Fsr1);
            assert!(!visible(app.controls[VSR_HIGH_BITRATE]) && !enabled(app.controls[VSR_HIGH_BITRATE]));
            assert!(!visible(app.controls[LEVEL + 3]) && !enabled(app.controls[LEVEL + 3]));
            app.change(LEVEL, 0);
            assert_eq!(app.config.video.quality, 4);
            choose(&mut app, Upscaler::Vsr);
            assert_eq!(SendMessageW(app.controls[VSR_HIGH_BITRATE], BM_GETCHECK, None, None).0, 1);
            app.change(VSR_STANDARD, 0);
            assert_eq!(app.worker_settings().video.vsr_model, VsrModel::Standard);
            app.high_bitrate_available = false;
            app.config.video.vsr_model = VsrModel::HighBitrate;
            assert_eq!(app.worker_settings().video.vsr_model, VsrModel::Standard);
            app.upscaler_labels();
            assert_eq!(SendMessageW(app.controls[VSR_STANDARD], BM_GETCHECK, None, None).0, 1);
            app.config.video.vsr_model = VsrModel::Standard;
            assert!(enabled(app.controls[VSR_STANDARD]) && !enabled(app.controls[VSR_HIGH_BITRATE]));
            app.change(VSR_HIGH_BITRATE, 0);
            assert_eq!(app.config.video.vsr_model, VsrModel::Standard);
            assert_eq!(SendMessageW(app.controls[LEVEL + 3], BM_GETCHECK, None, None).0, 1);
            assert!(app.config.video.hdr);
            app.change(HDR, 0);
            assert!(!visible(app.controls[PEAK]));
            assert!(visible(app.controls[LEVEL]));

            // The adapter result can arrive after the user has changed algorithms.
            let pending = |app: &mut App, supported: bool| {
                app.vsr_available = false;
                app.config.video.upscaler = Upscaler::Vsr;
                app.rtx_probe =
                    Some((std::thread::spawn(move || if supported { crate::gpu::VSR } else { 0 }), Upscaler::Nis));
                app.upscaler_labels();
                app.layout();
                assert_eq!(selection(menu), Some(Upscaler::Vsr as usize));
                assert_eq!(app.worker_settings().video.upscaler, Upscaler::Off);
                assert!(!visible(app.controls[LEVEL]));
            };
            let resolve = |app: &mut App| {
                while !app.rtx_probe.as_ref().unwrap().0.is_finished() {
                    std::thread::yield_now();
                }
                app.finish_rtx_probe();
            };
            pending(&mut app, false);
            resolve(&mut app);
            assert_eq!(selection(menu), Some(Upscaler::Nis as usize));
            assert_eq!(app.worker_settings().video.upscaler, Upscaler::Nis);
            pending(&mut app, true);
            choose(&mut app, Upscaler::Fsr1);
            resolve(&mut app);
            assert_eq!(app.worker_settings().video.upscaler, Upscaler::Fsr1);
            assert!(!visible(app.controls[LEVEL]));
            pending(&mut app, true);
            resolve(&mut app);
            assert_eq!(app.worker_settings().video.upscaler, Upscaler::Vsr);
            assert_eq!(selection(menu), Some(Upscaler::Vsr as usize), "saved VSR disappeared after probing");
            assert!(visible(app.controls[LEVEL]));
            for (i, appearance) in Appearance::ALL.into_iter().enumerate() {
                app.change_interface(WM_APPEARANCE, i);
                assert_eq!(app.config.appearance, appearance);
            }
            for (i, lang) in Language::ALL.into_iter().enumerate() {
                SendMessageW(app.controls[LANGUAGE], CB_SETCURSEL, Some(WPARAM(i)), None);
                app.change(LANGUAGE, CBN_SELCHANGE as usize);
                assert_eq!(app.config.language, lang);
                assert_eq!(app.config.appearance, Appearance::Dark);
                assert!(text_matches(app.controls[VSR_STANDARD], &wide(lang.text(Text::VsrStandard))));
                assert!(text_matches(app.controls[VSR_HIGH_BITRATE], &wide(lang.text(Text::VsrHighBitrate))));
            }
            drop(app);
            DestroyWindow(window).unwrap();
        }
    }
}
