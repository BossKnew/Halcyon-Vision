use crate::{
    audio::AudioReport,
    gpu::{FlowUsage, Presentation, ReflexDetails, ReflexState, ScanoutSample},
    i18n::{Language, Text},
    latency_trace::LatencyTrace,
    settings::{Backend, DisplaySync, NrEdition, NrFallback, NrModel, ReflexMode, Settings, Upscaler},
    video::{Signal, VideoFormat},
};
use std::{
    collections::VecDeque,
    fmt::Write,
    sync::Arc,
    time::{Duration, Instant},
};

mod report;

#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Stage {
    Copy,
    Dedup,
    Queue,
    Upload,
    Flow,
    Generation,
    Alignment,
    Present,
    Display,
    VideoVsr,
    VideoHdr,
    VideoSpatial,
    NeuralRendering,
    XellWait,
    BalanceAnalysis,
    XessPresent,
    SyncPresent,
}

pub(crate) const STAGES: [(Text, &str); 17] = [
    (Text::Copy, "capture_copy"),
    (Text::Deduplicate, "deduplication"),
    (Text::Queue, "queue"),
    (Text::Upload, "upload_conversion"),
    (Text::OpticalFlow, "optical_flow"),
    (Text::Generation, "generation"),
    (Text::Alignment, "alignment"),
    (Text::Present, "present"),
    (Text::DisplayEstimate, "display_estimate"),
    (Text::RtxVsr, "rtx_vsr"),
    (Text::RtxHdr, "rtx_hdr"),
    (Text::Upscaler, "spatial_filter"),
    (Text::NrLatency, "dlss_nr"),
    (Text::XellWait, "xell_wait"),
    (Text::BalanceAnalysis, "white_balance_analysis"),
    (Text::XessPresent, "xess_present_call"),
    (Text::SyncPresent, "dxgi_present_call"),
];

const WINDOW: usize = 2048;

// The report keeps the latest WINDOW samples. Only an open dashboard
// needs a second, time-limited window for each stage.
#[derive(Default)]
struct Series {
    samples: VecDeque<f64>,
    dashboard: Option<Recent>,
}

fn percentiles(values: &mut [f64]) -> Option<[f64; 3]> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable_by(f64::total_cmp);
    Some([50, 95, 99].map(|p| values[(values.len() * p).div_ceil(100) - 1]))
}

impl Series {
    fn add(&mut self, value: f64) {
        if self.samples.len() == WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(value);
        if let Some(window) = &mut self.dashboard {
            window.push(value);
        }
    }

    fn tails(&self, scratch: &mut Vec<f64>) -> Option<[f64; 3]> {
        scratch.clear();
        scratch.extend(self.samples.iter().copied());
        percentiles(scratch)
    }

    fn recent(&mut self, now: Instant, scratch: &mut Vec<f64>) -> Option<[f64; 3]> {
        self.dashboard.as_mut()?.values(now, scratch);
        percentiles(scratch)
    }
}

fn p50_p95([p50, p95, _]: [f64; 3]) -> [f64; 2] {
    [p50, p95]
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct LiveMeters<T> {
    pub input: T,
    pub generation: T,
    pub enhancement: T,
    pub submit: T,
    pub display: T,
    pub nr: T,
    pub flow: T,
}

impl LiveMeters<Recent> {
    fn medians(&mut self, now: Instant, scratch: &mut Vec<f64>) -> LiveMeters<Option<f64>> {
        let mut median = |series: &mut Recent| series.median(now, scratch);
        LiveMeters {
            input: median(&mut self.input),
            generation: median(&mut self.generation),
            enhancement: median(&mut self.enhancement),
            submit: median(&mut self.submit),
            display: median(&mut self.display),
            nr: median(&mut self.nr),
            flow: median(&mut self.flow),
        }
    }

    fn clear(&mut self) {
        let Self { input, generation, enhancement, submit, display, nr, flow } = self;
        for meter in [input, generation, enhancement, submit, display, nr, flow] {
            meter.0.clear();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PacingDetails {
    pub frame_low: Option<f64>,
    pub longest_ms: Option<f64>,
    pub stutters: Option<u32>,
}

pub(crate) const FRAME_LOW_WINDOW: Duration = Duration::from_secs(30);
pub(crate) const PACING_WINDOW: Duration = Duration::from_secs(10);
const PACING_SPAN: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub fallbacks: crate::fallbacks::FallbackLog,
    pub signal: Signal,
    pub detail: String,
    pub backend_error: String,
    pub vfg_indexed: bool,
    pub vfg_inference_size: Option<[u32; 2]>,
    pub vfg_opportunities: u64,
    // New, interpolable source pairs, including when the selected provider failed.
    pub interpolation_pairs: u64,
    pub sampled_at: Option<Instant>,
    // Includes proxy scanouts that cannot be matched to an input/latency marker.
    pub displayed: u64,
    pub vfg_feature_reuses: u64,
    pub vfg_spatial_reuses: u64,
    pub vfg_indexed_frames: u64,
    pub vfg_timed_cache_frames: u64,
    pub vfg_input_reuses: u64,
    pub vfg_index_error: String,
    pub nr_model: Option<NrModel>,
    pub nr_fallback: Option<NrFallback>,
    pub nr_frames: u64,
    pub nr_applied: bool,
    pub nr_error: String,
    pub flow_error: String,
    pub flow_active: bool,
    pub flow_usage: FlowUsage,
    pub captured: u64,
    pub unique: u64,
    pub generated: u64,
    pub presented: u64,
    pub held: u64,
    pub skipped: u64,
    pub timeouts: u64,
    pub smooth_fallbacks: u64,
    pub competitive_fallbacks: u64,
    pub capture_replaced: u64,
    pub sampling: crate::video::SamplingStats,
    pub decoder: Option<crate::file_playback::DecodeStats>,
    pub decoded_textures: u64,
    pub direct_uploads: u64,
    pub pool: [u64; 8],
    pub staged_uploads: u64,
    pub display_sync: Option<DisplaySync>,
    pub present_options: Option<[u32; 2]>,
    pub tearing_supported: bool,
    pub driver_vrr: Option<crate::gpu::VrrStatus>,
    pub fullscreen: bool,
    pub composition: Option<i32>,
    pub vrr_active_samples: u64,
    pub vrr_samples: u64,
    pub balance_tint: Option<[f32; 4]>,
    pub display_refresh_hz: Option<f64>,
    pub simulated_display_hz: Option<f64>,
    pub scanout: ScanoutReport,
    pub display_lock: DisplayLockReport,
    pub original_submit_ms: Option<[f64; 3]>,
    pub reflex: ReflexReport,
    pub scanout_releases: u64,
    pub excess_present_credits: u64,
    pub capture_fps: f64,
    pub live_input: Option<[f64; 2]>,
    pub unique_fps: f64,
    pub present_fps: f64,
    // 2 s FPS, 10 s confirmed display low, and submission estimate flag for FPS.
    pub live_output: (Option<f64>, Option<f64>, bool),
    pub live_submit_low: Option<f64>,
    pub live_pacing: PacingDetails,
    pub output_epoch: u64,
    // A seek or input change breaks playback. Ordinary cuts can reset the
    // display clock without interrupting delivery of the same stream.
    pub playback_epoch: u64,
    pub display_fps: Option<f64>,
    pub low_fps: Option<f64>,
    pub target_fps: f64,
    pub requested_multiplier: u32,
    pub effective_multiplier: u32,
    pub stages: [Option<[f64; 2]>; STAGES.len()],
    pub adapter_id: u64,
    pub adapter_fallback: bool,
    pub output_size: [u32; 2],
    pub monitor_hz: Option<f64>,
    pub active_backend: Option<Backend>,
    pub applied_settings: Option<Settings>,
    pub video_effects: u32,
    pub live_ms: LiveMeters<Option<f64>>,
    pub intervals: Option<[f64; 2]>,
    pub first_frame_ms: Option<f64>,
    pub first_generated_ms: Option<f64>,
    pub first_continuous_fg_ms: Option<f64>,
    pub competitive_budget_skips: u64,
    pub competitive_recoveries: u64,
    pub source: Option<VideoFormat>,
    pub color: crate::video::ColorInfo,
    pub audio: Option<AudioReport>,
    pub rtx_video: VideoReport,
    pub spatial_video: SpatialReport,
}

#[derive(Clone, Default)]
pub(crate) struct VideoReport {
    pub vsr_requested: bool,
    pub hdr_requested: bool,
    pub hdr_peak_nits: Option<i32>,
    pub auto_peak: bool,
    pub peak_fallback: bool,
    pub vsr_frames: u64,
    pub hdr_frames: u64,
    pub display_hdr: bool,
    pub output_hdr: bool,
    pub vsr_error: String,
    pub hdr_error: String,
}

#[derive(Clone, Default)]
pub(crate) struct SpatialReport {
    pub filter: Upscaler,
    pub ngu_settings: Option<[u32; 3]>,
    pub sharpness: Option<i32>,
    pub nis_threads: u32,
    pub upscaled_frames: u64,
    pub sharpened_frames: u64,
    pub error: String,
}

#[derive(Clone, Default)]
pub(crate) struct ScanoutReport {
    pub original_frames: u64,
    pub generated_frames: u64,
    pub dropped: u64,
    pub ambiguous_intervals: u64,
    pub repeated_refreshes: u64,
    pub sample_overruns: u64,
    pub discontinuities: u64,
    pub max_poll_gap_ms: Option<f64>,
    pub observed_fps: Option<f64>,
    pub original_ms: Option<[f64; 3]>,
    pub generated_ready_ms: Option<[f64; 3]>,
}

#[derive(Clone, Default)]
pub(crate) struct DisplayLockReport {
    pub requested: bool,
    pub prepared: u64,
    pub submitted: u64,
    pub confirmed: u64,
    pub missed: u64,
    pub fallbacks: u64,
    pub suspensions: u64,
}

#[derive(Clone, Default)]
pub(crate) struct ReflexReport {
    pub requested: ReflexMode,
    pub details: ReflexDetails,
    pub sleep_ms: Option<[f64; 3]>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            signal: Signal::Waiting,
            detail: String::new(),
            fallbacks: Default::default(),
            backend_error: String::new(),
            vfg_inference_size: None,
            vfg_opportunities: 0,
            vfg_feature_reuses: 0,
            vfg_spatial_reuses: 0,
            interpolation_pairs: 0,
            sampled_at: None,
            displayed: 0,
            vfg_indexed: false,
            vfg_indexed_frames: 0,
            vfg_timed_cache_frames: 0,
            vfg_input_reuses: 0,
            vfg_index_error: String::new(),
            nr_model: None,
            nr_fallback: None,
            nr_frames: 0,
            nr_applied: false,
            nr_error: String::new(),
            flow_error: String::new(),
            flow_active: false,
            flow_usage: FlowUsage::default(),
            captured: 0,
            unique: 0,
            generated: 0,
            presented: 0,
            held: 0,
            skipped: 0,
            timeouts: 0,
            smooth_fallbacks: 0,
            competitive_fallbacks: 0,
            capture_replaced: 0,
            sampling: Default::default(),
            display_sync: None,
            display_refresh_hz: None,
            pool: [0; 8],
            decoder: None,
            decoded_textures: 0,
            direct_uploads: 0,
            staged_uploads: 0,
            scanout: ScanoutReport::default(),
            display_lock: DisplayLockReport::default(),
            original_submit_ms: None,
            reflex: ReflexReport::default(),
            scanout_releases: 0,
            excess_present_credits: 0,
            capture_fps: 0.0,
            live_input: None,
            unique_fps: 0.0,
            present_fps: 0.0,
            live_output: (None, None, false),
            live_submit_low: None,
            live_pacing: PacingDetails::default(),
            output_epoch: 0,
            playback_epoch: 0,
            display_fps: None,
            low_fps: None,
            target_fps: 0.0,
            requested_multiplier: 1,
            adapter_id: 0,
            adapter_fallback: false,
            output_size: [0; 2],
            monitor_hz: None,
            active_backend: None,
            applied_settings: None,
            video_effects: 0,
            live_ms: LiveMeters::default(),
            effective_multiplier: 1,
            stages: [None; STAGES.len()],
            intervals: None,
            first_frame_ms: None,
            source: None,
            color: Default::default(),
            audio: None,
            rtx_video: VideoReport::default(),
            spatial_video: SpatialReport::default(),
            first_generated_ms: None,
            first_continuous_fg_ms: None,
            competitive_budget_skips: 0,
            competitive_recoveries: 0,
            simulated_display_hz: None,
            present_options: None,
            tearing_supported: false,
            driver_vrr: None,
            fullscreen: false,
            composition: None,
            vrr_active_samples: 0,
            vrr_samples: 0,
            balance_tint: None,
        }
    }
}

impl Snapshot {
    pub fn ui_output(&self, playing: bool) -> (Option<f64>, Option<f64>, bool) {
        if !playing {
            return (None, None, false);
        }
        let (fps, low, estimated) = self.live_output;
        (fps, low.or(self.live_submit_low), estimated)
    }

    fn stutter_threshold(&self) -> Option<Duration> {
        let mut fps = self.target_fps;
        if !fps.is_finite() || fps <= 0.0 {
            return None;
        }
        if let Some(hz) = self.simulated_display_hz.or(self.monitor_hz).filter(|&hz| hz > 0.0) {
            fps = fps.min(hz);
        }
        Duration::try_from_secs_f64((2.0 / fps).max(0.025)).ok()
    }

    pub fn board(&self, lang: Language) -> String {
        let value = |fps: Option<f64>| fps.map(|x| lang.fps(x)).unwrap_or_else(|| "—".to_string());
        let mut board = format!(
            "{} {}  ·  {} {}  ·  {} {} FPS\r\n{} {}  ·  {} {} FPS\r\n1% Low {}     {}× → {}×\r\n",
            lang.text(Text::Capture),
            value(Some(self.capture_fps)),
            lang.text(Text::Unique),
            value(Some(self.unique_fps)),
            lang.text(Text::Target),
            value(Some(self.target_fps)),
            lang.text(Text::Submitted),
            value(Some(self.present_fps)),
            lang.text(Text::Output),
            value(self.display_fps),
            value(self.low_fps),
            self.requested_multiplier,
            self.effective_multiplier,
        );
        let _ = write!(
            board,
            "{} {}  ·  {} {}  ·  {} {}  ·  {} {}\r\n",
            lang.text(Text::Generated),
            self.generated,
            lang.text(Text::Held),
            self.held,
            lang.text(Text::Skipped),
            self.skipped,
            lang.text(Text::Timeouts),
            self.timeouts
        );
        let _ = write!(board, "\r\nP50 / P95 · ms\r\n");
        for ((key, _), pair) in STAGES.iter().zip(self.stages) {
            if matches!(key, Text::DisplayEstimate) {
                continue;
            }
            if matches!(key, Text::RtxVsr) && !self.rtx_video.vsr_requested
                || matches!(key, Text::RtxHdr) && !self.rtx_video.hdr_requested
                || matches!(key, Text::Upscaler) && self.spatial_video.filter == Upscaler::Off
            {
                continue;
            }
            let text = pair
                .map_or_else(|| "—".to_string(), |[p50, p95]| format!("{} / {}", lang.decimal(p50), lang.decimal(p95)));
            let label =
                if matches!(key, Text::Upscaler) { self.spatial_video.filter.label(lang) } else { lang.text(*key) };
            let _ = write!(board, "{label}  {text}\r\n");
        }
        for (label, latency) in
            [(Text::OriginalSubmit, self.original_submit_ms), (Text::OriginalScanout, self.scanout.original_ms)]
        {
            let text = latency.map_or_else(
                || "—".to_string(),
                |[p50, p95, _]| format!("{} / {}", lang.decimal(p50), lang.decimal(p95)),
            );
            let _ = write!(board, "{}  {}\r\n", lang.text(label), text);
        }
        if let Some([p50, p95]) = self.intervals {
            let _ = write!(board, "{}  {} / {}\r\n", lang.text(Text::Interval), lang.decimal(p50), lang.decimal(p95));
        }
        if let Some(first) = self.first_frame_ms {
            let _ = write!(board, "{}  {}\r\n", lang.text(Text::FirstFrame), lang.decimal(first));
        }
        if let Some(audio) = &self.audio {
            if audio.error.is_empty() {
                let delay = audio.delay_ms.map_or_else(|| "—".to_owned(), |ms| lang.decimal(ms));
                let _ = write!(board, "{}  {}\r\n", lang.text(Text::AudioDelay), delay);
            } else {
                let _ = write!(board, "{}\r\n", lang.text(Text::AudioUnavailable));
            }
        }
        let reflex = &self.reflex;
        let reflex_state = reflex.details.state();
        if reflex_state != ReflexState::Bypassed
            && (reflex.requested.enabled() || reflex_state != ReflexState::Provider)
        {
            let state = match reflex_state {
                ReflexState::Provider => Text::ReflexXell,
                ReflexState::Off | ReflexState::On if reflex.details.driver_enabled == 1 => Text::On,
                ReflexState::Off | ReflexState::On if reflex.details.driver_enabled == 0 => Text::Off,
                _ => Text::RtxVideoUnavailable,
            };
            let _ = write!(board, "{}  {}\r\n", lang.text(Text::Reflex), lang.text(state));
            if let Some([p50, p95, _]) = reflex.sleep_ms {
                let _ =
                    write!(board, "{}  {} / {}\r\n", lang.text(Text::ReflexWait), lang.decimal(p50), lang.decimal(p95));
            }
        }
        board
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum FrameKind {
    Original,
    Generated,
    Held,
}

#[derive(Clone, Copy)]
pub(crate) struct PresentFrame {
    pub kind: FrameKind,
    pub sequence: u64,
    pub previous: Option<u64>,
    pub arrival: Instant,
    pub generation_ready: Option<Instant>,
    pub target_refresh: Option<u32>,
}

#[derive(Clone, Copy)]
pub(crate) struct RefreshGrid {
    pub anchor: Instant,
    pub period: Duration,
    pub index: u32,
}

impl RefreshGrid {
    pub fn next(self, at: Instant) -> u32 {
        let ahead = at.saturating_duration_since(self.anchor).as_nanos().div_ceil(self.period.as_nanos());
        self.index.wrapping_add((ahead as u32).max(1))
    }

    pub fn time(self, index: u32) -> Instant {
        let offset = index.wrapping_sub(self.index) as i32;
        if offset >= 0 {
            self.anchor + self.period * offset as u32
        } else {
            self.anchor - self.period * offset.unsigned_abs()
        }
    }
}

#[derive(Default)]
struct RefreshClock {
    // Observed cadence is diagnostic only. Never feed it back into the
    // multiplier or phase-lock logic when the driver varies scanout.
    observed: Option<(Instant, f64)>,
    sample: Option<ScanoutSample>,
    ticks: Option<f64>,
    phase: Option<RefreshGrid>,
    stable: u8,
}

impl RefreshClock {
    fn observe(&mut self, sample: ScanoutSample, now: Instant, qpc: u64, frequency: u64, refresh: f64) -> Option<u64> {
        let nominal = frequency as f64 / refresh;
        let age = qpc.checked_sub(sample.sync_qpc)?;
        if let Some(previous) = self.sample
            && sample.sync_qpc > previous.sync_qpc
        {
            let count = sample.sync_refresh.wrapping_sub(previous.sync_refresh);
            if (1..=8).contains(&count) {
                let ticks = (sample.sync_qpc - previous.sync_qpc) as f64 / f64::from(count);
                if ticks >= nominal * 0.75 && ticks <= frequency as f64 / 10.0 {
                    let prior = self.observed.filter(|(at, last)| {
                        now.saturating_duration_since(*at) < Duration::from_millis(500)
                            && (ticks / *last - 1.0).abs() <= 0.10
                    });
                    self.observed = Some((now, prior.map_or(ticks, |(_, t)| t * 0.8 + ticks * 0.2)));
                }
                if (nominal * 0.90..=nominal * 1.10).contains(&ticks) {
                    let filtered = self.ticks.map_or(ticks, |last| last * 0.875 + ticks * 0.125);
                    self.stable =
                        if (ticks - nominal).abs() <= nominal * 0.02 && (ticks - filtered).abs() <= nominal * 0.02 {
                            self.stable.saturating_add(1)
                        } else {
                            0
                        };
                    self.ticks = Some(filtered);
                    if let Some(anchor) = now.checked_sub(Duration::from_secs_f64(age as f64 / frequency as f64)) {
                        self.phase = Some(RefreshGrid {
                            anchor,
                            period: Duration::from_secs_f64(filtered / frequency as f64),
                            index: sample.sync_refresh,
                        });
                    }
                } else {
                    self.stable = 0;
                    self.phase = None;
                    self.ticks = None;
                }
            } else if count == 0 {
                // A second flip may refer to the same refresh under VRR.
                // Do not advance the time anchor or invalidate a recent reading.
                return (sample.sync_refresh == sample.present_refresh).then_some(sample.sync_qpc);
            } else {
                *self = Self::default();
            }
        }
        self.sample = Some(sample);
        let behind = sample.sync_refresh.wrapping_sub(sample.present_refresh);
        if behind > 8 {
            return None;
        }
        sample.sync_qpc.checked_sub((f64::from(behind) * self.observed.map_or(nominal, |(_, t)| t)).round() as u64)
    }

    fn grid(&self, now: Instant, max_age: u32) -> Option<RefreshGrid> {
        let grid = self.phase?;
        (now.saturating_duration_since(grid.anchor) <= grid.period * max_age).then_some(grid)
    }
}

struct Displayed {
    id: u32,
    refresh: u32,
    qpc: u64,
    observed_until: u32,
}

#[derive(Default)]
struct DisplayIntervals(VecDeque<(f64, bool)>);

impl DisplayIntervals {
    fn add(&mut self, elapsed_ms: f64, complete: bool) {
        if self.0.len() == WINDOW {
            self.0.pop_front();
        }
        self.0.push_back((elapsed_ms, complete));
    }

    fn rates(&self) -> (Option<f64>, Option<f64>, Option<f64>) {
        if self.0.is_empty() {
            return (None, None, None);
        }
        // An ambiguous gap may contain more than one update. Retain its elapsed
        // time in the observed rate, but withhold the display rate and 1% Low.
        let elapsed = self.0.iter().map(|(ms, _)| ms).sum::<f64>();
        let updates = self.0.iter().filter(|(ms, _)| *ms > 0.0).count();
        let observed = (elapsed > 0.0).then(|| updates as f64 * 1000.0 / elapsed);
        if self.0.iter().any(|(_, complete)| !complete) {
            return (observed, None, None);
        }
        let mut intervals: Vec<_> = self.0.iter().map(|&(ms, _)| ms).collect();
        (observed, observed, one_percent_low(&mut intervals))
    }
}

pub(crate) fn frame_age(now: Instant, arrival: Instant, at_qpc: u64, qpc: u64, frequency: u64) -> Option<Duration> {
    if frequency == 0 || at_qpc == 0 {
        return None;
    }
    let before_now = Duration::from_secs_f64(qpc.checked_sub(at_qpc)? as f64 / frequency as f64);
    now.saturating_duration_since(arrival).checked_sub(before_now)
}

// The on-screen strip uses a short moving median. Diagnostic reports keep
// their original distributions and tails. Combine only timings of one frame.
#[derive(Default)]
struct Recent(VecDeque<(Instant, f64)>);

struct OutputSample {
    at: Instant,
    frames: u32,
    // Record the decision with this interval's target. A later rate change
    // must not reclassify the previous ten seconds of playback.
    stutter: Option<bool>,
}

#[derive(Default)]
struct OutputWindow(VecDeque<OutputSample>);

fn one_percent_low(intervals_ms: &mut [f64]) -> Option<f64> {
    if intervals_ms.len() < 100 {
        return None;
    }
    slowest_percent_fps(intervals_ms)
}

// Use exactly 1% of the measured intervals, weighting the boundary interval.
// This avoids moving from one whole worst frame to two when sample 101 arrives.
fn slowest_percent_fps(intervals_ms: &mut [f64]) -> Option<f64> {
    let count = intervals_ms.len();
    if count == 0 {
        return None;
    }
    let boundary = count - count.div_ceil(100);
    let (_, pivot, slower) = intervals_ms.select_nth_unstable_by(boundary, f64::total_cmp);
    let weight = if count.is_multiple_of(100) { 1.0 } else { (count % 100) as f64 / 100.0 };
    let duration = slower.iter().sum::<f64>() + *pivot * weight;
    (duration > 0.0).then(|| 10.0 * count as f64 / duration)
}

impl OutputWindow {
    fn push(&mut self, at: Instant, frames: u32, threshold: Option<Duration>) {
        let previous = self.0.back();
        if frames == 0 || previous.is_some_and(|last| at <= last.at) {
            return;
        }
        // Compare at microsecond precision so rounding a fractional refresh
        // to adjacent clock ticks doesn't split a run of double intervals.
        let stutter = previous.zip(threshold).map(|(last, limit)| (at - last.at).as_micros() >= limit.as_micros());
        if self.0.len() == 65_536 {
            self.0.pop_front();
        }
        self.0.push_back(OutputSample { at, frames, stutter });
    }

    fn fps(&mut self, now: Instant) -> Option<f64> {
        while self.0.front().is_some_and(|s| now.saturating_duration_since(s.at) > FRAME_LOW_WINDOW) {
            self.0.pop_front();
        }
        let last = self.0.back()?.at;
        if now.saturating_duration_since(last) > Duration::from_secs(1) {
            return None;
        }
        let mut start = last;
        let mut count = 0u64;
        for i in (1..self.0.len()).rev() {
            let sample = &self.0[i];
            if now.saturating_duration_since(sample.at) > Duration::from_secs(2) {
                break;
            }
            count += u64::from(sample.frames);
            start = self.0[i - 1].at;
        }
        (last > start).then(|| count as f64 / (last - start).as_secs_f64())
    }

    fn rates(&mut self, now: Instant, scratch: &mut Vec<f64>) -> (Option<f64>, Option<f64>, PacingDetails) {
        let fps = self.fps(now);
        // A batched SDK present supplies a count, but no individual output timestamps.
        if fps.is_none() || self.0.iter().any(|s| s.frames != 1) {
            return (fps, None, PacingDetails::default());
        }

        scratch.clear();
        let first = self.0.partition_point(|s| now.saturating_duration_since(s.at) > PACING_WINDOW).max(1);
        scratch.extend(self.0.iter().zip(self.0.iter().skip(1)).map(|(a, b)| (b.at - a.at).as_secs_f64() * 1000.));
        let longest_ms = scratch[first - 1..].iter().copied().reduce(f64::max);
        let frame_low = one_percent_low(scratch);
        scratch.clear();

        // For each endpoint in the last 10 s, take the shortest run of whole
        // intervals spanning at least 200 ms. Its start may precede the cutoff.
        // Both indices move forward, even for a high-refresh display.
        let mut start = first - 1;
        while start > 0 && self.0[first].at - self.0[start].at < PACING_SPAN {
            start -= 1;
        }
        let mut stutters = None;
        let mut in_stutter = false;
        for end in first..self.0.len() {
            let sample = &self.0[end];
            if let Some(slow) = sample.stutter {
                *stutters.get_or_insert(0) += u32::from(slow && !in_stutter);
            }
            in_stutter = sample.stutter == Some(true);
            while start + 1 < end && sample.at - self.0[start + 1].at >= PACING_SPAN {
                start += 1;
            }
            let elapsed = sample.at - self.0[start].at;
            if elapsed >= PACING_SPAN {
                scratch.push(elapsed.as_secs_f64() * 1000. / (end - start) as f64);
            }
        }
        // Both lows warm up after the same 100 confirmed intervals. The
        // initial 200 ms has no complete lookback windows of its own.
        let low = frame_low.and_then(|_| slowest_percent_fps(scratch));
        (fps, low, PacingDetails { frame_low, longest_ms, stutters })
    }
}

impl Recent {
    fn push(&mut self, ms: f64) {
        if self.0.len() == 512 {
            self.0.pop_front();
        }
        self.0.push_back((Instant::now(), ms));
    }

    fn values(&mut self, now: Instant, values: &mut Vec<f64>) {
        while self.0.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) > Duration::from_secs(2)) {
            self.0.pop_front();
        }
        values.clear();
        values.extend(self.0.iter().map(|&(_, value)| value));
    }

    fn median(&mut self, now: Instant, values: &mut Vec<f64>) -> Option<f64> {
        self.values(now, values);
        if values.is_empty() {
            return None;
        }
        let middle = (values.len() - 1) / 2;
        Some(*values.select_nth_unstable_by(middle, f64::total_cmp).1)
    }
}

pub(crate) struct Metrics {
    input_counts: VecDeque<(Instant, u64, u64)>,
    output_submitted: OutputWindow,
    output_displayed: OutputWindow,
    generation_submitted: bool,
    generation_displayed: bool,
    live: LiveMeters<Recent>,
    live_scratch: Vec<f64>,
    input_ages: VecDeque<(u64, f64)>,
    pub value: Snapshot,
    stages: [Series; STAGES.len()],
    intervals: Series,
    display: DisplayIntervals,
    original_submit: Series,
    original_display: Series,
    generated_display: Series,
    reflex_sleep: Series,
    refresh_clock: RefreshClock,
    started: Instant,
    last_submit: Option<Instant>,
    last_display: Option<Displayed>,
    scanout_delay: Option<(Instant, Duration)>,
    submitted: VecDeque<(u32, u64, PresentFrame)>,
    pub trace: Option<Arc<LatencyTrace>>,
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            value: Snapshot::default(),
            input_counts: VecDeque::new(),
            output_submitted: OutputWindow::default(),
            output_displayed: OutputWindow::default(),
            generation_submitted: false,
            generation_displayed: false,
            live: LiveMeters::default(),
            live_scratch: Vec::new(),
            input_ages: VecDeque::with_capacity(64),
            stages: std::array::from_fn(|_| Series::default()),
            intervals: Series::default(),
            display: DisplayIntervals::default(),
            original_submit: Series::default(),
            original_display: Series::default(),
            generated_display: Series::default(),
            reflex_sleep: Series::default(),
            refresh_clock: RefreshClock::default(),
            started: Instant::now(),
            last_submit: None,
            last_display: None,
            scanout_delay: None,
            submitted: VecDeque::with_capacity(16),
            trace: None,
        }
    }

    pub fn begin_upload(&mut self, sequence: u64, age: Duration) {
        if self.input_ages.len() == 64 {
            self.input_ages.pop_front();
        }
        self.input_ages.push_back((sequence, age.as_secs_f64() * 1000.0));
    }

    pub fn finish_upload(&mut self, sequence: u64, ms: f64) {
        if let Some(index) = self.input_ages.iter().position(|&(id, _)| id == sequence) {
            let (_, age) = self.input_ages.remove(index).unwrap();
            self.live.input.push(age + ms);
        }
    }

    pub fn enhancement(&mut self, times: [f64; 3]) {
        if times.iter().any(|t| *t >= 0.0) {
            self.live.enhancement.push(times.into_iter().map(|t| t.max(0.0)).sum());
        }
    }

    pub fn add(&mut self, stage: Stage, elapsed: Duration) {
        let ms = elapsed.as_secs_f64() * 1000.0;
        match stage {
            Stage::Generation => self.live.generation.push(ms),
            Stage::NeuralRendering => self.live.nr.push(ms),
            Stage::Flow => self.live.flow.push(ms),
            _ => {}
        }
        self.stages[stage as usize].add(ms);
    }

    pub fn reset_flow_meter(&mut self) {
        self.live.flow.0.clear();
        if let Some(window) = &mut self.stages[Stage::Flow as usize].dashboard {
            window.0.clear();
        }
    }

    pub fn configure_reflex(&mut self, mode: ReflexMode) {
        self.value.reflex = ReflexReport { requested: mode, ..ReflexReport::default() };
        self.reflex_sleep.samples.clear();
        if let Some(window) = &mut self.reflex_sleep.dashboard {
            window.0.clear();
        }
    }

    pub fn reflex_slept(&mut self, elapsed: Duration) {
        self.reflex_sleep.add(elapsed.as_secs_f64() * 1000.0);
    }

    pub fn reset_present_history(&mut self) {
        for window in self.dashboard_series().filter_map(|series| series.dashboard.as_mut()) {
            window.0.clear();
        }
        self.live.submit.0.clear();
        self.reset_scanout_history();
        self.input_counts.clear();
        self.value.output_epoch = self.value.output_epoch.wrapping_add(1);
        self.output_submitted.0.clear();
        self.generation_submitted = false;
        self.generation_displayed = false;
        self.last_submit = None;
    }

    fn reset_scanout_history(&mut self) {
        self.submitted.clear();
        self.output_displayed.0.clear();
        self.live.display.0.clear();
        self.last_display = None;
        self.scanout_delay = None;
        self.refresh_clock = RefreshClock::default();
    }

    pub fn lose_scanout_samples(&mut self) {
        self.reset_scanout_history();
        self.display.0.clear();
        self.value.display_refresh_hz = None;
    }

    pub fn reset_latency_samples(&mut self) {
        self.reset_present_history();
        self.display.0.clear();
        self.original_display.samples.clear();
        self.generated_display.samples.clear();
        self.original_submit.samples.clear();
        self.input_ages.clear();
        self.live.clear();
        self.value.scanout = ScanoutReport::default();
        self.value.display_sync = None;
        self.value.present_options = None;
        self.value.display_refresh_hz = None;
        self.stages[Stage::Display as usize].samples.clear();
    }

    pub fn next_refresh(&self, now: Instant, not_before: Instant) -> Option<Instant> {
        if self.value.driver_vrr.is_some_and(|s| s.active) {
            return None;
        }
        let grid = self.refresh_clock.grid(now, 4)?;
        Some(grid.time(grid.next(not_before)))
    }

    pub fn fixed_grid(&self, now: Instant) -> Option<RefreshGrid> {
        self.recent_fixed_grid(now, 4)
    }

    pub fn four_refresh_grid(&self, now: Instant) -> Option<RefreshGrid> {
        // With four refreshes per picture the old anchor expires exactly
        // as the next flip happens. If its receipt is in flight, allow a
        // clock correction and one refresh for delivery. This only predicts
        // scheduling phase. Never synthesize display or latency samples.
        self.recent_fixed_grid(now, if self.pending_scanout() { 6 } else { 4 })
    }

    fn recent_fixed_grid(&self, now: Instant, max_age: u32) -> Option<RefreshGrid> {
        if self.value.driver_vrr.is_some_and(|s| s.active) {
            return None;
        }
        let grid = self.refresh_clock.grid(now, max_age)?;
        // observe() already checks successive samples against the monitor's
        // nominal rate and the filtered grid. No list of monitor models/rates.
        (self.refresh_clock.stable >= 3).then_some(grid)
    }

    pub fn pending_scanout(&self) -> bool {
        !self.submitted.is_empty()
    }

    pub fn last_confirmed_interval(&self) -> Option<(Instant, Duration)> {
        if self.pending_scanout() {
            return None;
        }
        let mut recent = self.output_displayed.0.iter().rev();
        let last = recent.next()?.at;
        Some((last, last - recent.next()?.at))
    }

    pub fn last_submission(&self) -> Option<Instant> {
        self.output_submitted.0.back().map(|s| s.at)
    }

    pub fn scanout_delay(&self, now: Instant) -> Option<Duration> {
        self.scanout_delay
            .filter(|(at, _)| now.saturating_duration_since(*at) < Duration::from_millis(500))
            .map(|(_, delay)| delay)
    }

    pub fn present(&mut self, now: Instant, frame: PresentFrame, result: Presentation, qpc: u64, frequency: u64) {
        self.value.presented += u64::from(result.queued);
        let at = if frequency > 0 && result.submit_qpc > 0 && result.submit_qpc <= qpc {
            now.checked_sub(Duration::from_secs_f64((qpc - result.submit_qpc) as f64 / frequency as f64)).unwrap_or(now)
        } else {
            now
        };
        // Exclude preview originals while the frame generator was loading.
        if !self.generation_submitted && frame.kind == FrameKind::Generated && result.queued > 0 {
            self.output_submitted.0.clear();
            self.generation_submitted = true;
        }
        self.output_submitted.push(at, result.queued, None);
        self.value.display_sync = Some(result.sync);
        self.value.present_options = Some([result.interval, result.flags]);
        if let Some(previous) = self.last_submit.replace(now) {
            self.intervals.add((now - previous).as_secs_f64() * 1000.0);
        }
        if result.submitted_id != 0 {
            if self.submitted.len() == 32 {
                self.submitted.pop_front();
            }
            self.submitted.push_back((result.submitted_id, result.submit_qpc, frame));
        }
        if let Some(trace) = &self.trace {
            let stage = match frame.kind {
                FrameKind::Original => "present_original",
                FrameKind::Generated => "present_generated",
                FrameKind::Held => "present_held",
            };
            trace.record(stage, result.submit_qpc, frame.sequence, frame.previous, u64::from(result.submitted_id));
            trace.record("present_end", qpc, frame.sequence, frame.previous, u64::from(result.queued));
        }
        if frame.kind == FrameKind::Original
            && let Some(age) = frame_age(now, frame.arrival, result.submit_qpc, qpc, frequency)
        {
            self.original_submit.add(age.as_secs_f64() * 1000.0);
            self.live.submit.push(age.as_secs_f64() * 1000.0);
        }
    }

    pub fn scanout(
        &mut self,
        sample: ScanoutSample,
        now: Instant,
        qpc: u64,
        frequency: u64,
        refresh: f64,
        proxy: bool,
    ) -> Option<Duration> {
        if frequency == 0 || refresh <= 0.0 || sample.observed_qpc > qpc {
            return None;
        }
        let display_qpc = self.refresh_clock.observe(sample, now, qpc, frequency, refresh)?;
        self.value.display_refresh_hz = self.refresh_clock.observed.map(|(_, ticks)| frequency as f64 / ticks);
        // A tearing flip supplies clock observations only. It has no reliable
        // per-image receipt to feed the drop counter or the audio synchronizer.
        if self.value.display_sync == Some(DisplaySync::Vrr) {
            return None;
        }
        let mut dated = true;
        if let Some(last) = &mut self.last_display {
            let presents = sample.present_id.wrapping_sub(last.id);
            if presents == 0 {
                last.observed_until = sample.sync_refresh;
                return None;
            }
            if presents > i32::MAX as u32 {
                return None;
            }
            let refreshes = sample.present_refresh.wrapping_sub(last.refresh);
            if refreshes > i32::MAX as u32 {
                return None;
            }
            dated = display_qpc > last.qpc && refreshes > 0;
            // The final refresh shows the new ID. Reserve preceding refreshes that still
            // carried the old ID, then bound what the missing IDs could have displayed in.
            let observed_repeats = last.observed_until.wrapping_sub(last.refresh).min(refreshes.saturating_sub(1));
            let available = refreshes - observed_repeats;
            let complete = dated && presents.min(available) == 1;
            if dated {
                self.value.scanout.dropped += u64::from(presents.saturating_sub(available));
                self.value.scanout.repeated_refreshes += u64::from(refreshes - presents.min(available));
            }
            self.value.scanout.ambiguous_intervals += u64::from(!complete);
            let elapsed = if dated { (display_qpc - last.qpc) as f64 * 1000.0 / frequency as f64 } else { 0.0 };
            self.display.add(elapsed, complete);
            if !complete {
                // The elapsed time can still be measured, but the missing
                // receipt breaks the sequence used to qualify fixed pacing.
                self.refresh_clock.stable = 0;
                self.output_displayed.0.clear();
            }
        } else if !(proxy && sample.present_id != 0)
            && !self.submitted.iter().any(|(id, _, _)| *id == sample.present_id)
        {
            return None;
        }
        // The model loads while preview originals are already visible. Start
        // the live window at the first confirmed generated flip, not when a
        // job was queued. Keep all startup intervals in the diagnostic report.
        if !self.generation_displayed
            && !proxy
            && self
                .submitted
                .iter()
                .any(|(id, _, frame)| *id == sample.present_id && frame.kind == FrameKind::Generated)
        {
            self.generation_displayed = true;
            self.output_displayed.0.clear();
            self.value.output_epoch = self.value.output_epoch.wrapping_add(1);
        }
        self.last_display = Some(Displayed {
            id: sample.present_id,
            refresh: sample.present_refresh,
            qpc: display_qpc,
            observed_until: sample.sync_refresh,
        });
        if display_qpc <= qpc
            && let Some(at) = now.checked_sub(Duration::from_secs_f64((qpc - display_qpc) as f64 / frequency as f64))
        {
            self.output_displayed.push(at, 1, self.value.stutter_threshold());
            self.value.displayed += 1;
            if let Some(trace) = &self.trace {
                // Includes receipts without an input latency marker. The
                // window length identifies the first sample after a gap.
                trace.record(
                    "display_sample",
                    display_qpc,
                    self.value.displayed,
                    Some(u64::from(sample.present_id)),
                    self.output_displayed.0.len() as u64,
                );
            }
        }
        // The proxy forwards physical display statistics for both real and generated
        // frames. They measure cadence, but cannot be correlated with an input frame.
        if proxy {
            return None;
        }
        while let Some((id, _, _)) = self.submitted.front()
            && (1..=i32::MAX as u32).contains(&sample.present_id.wrapping_sub(*id))
        {
            self.submitted.pop_front();
        }
        let (_, submitted_at, frame) = self.submitted.pop_front_if(|(id, _, _)| *id == sample.present_id)?;
        if !dated || submitted_at > display_qpc {
            return None;
        }
        if let Some(target) = frame.target_refresh {
            if sample.present_refresh == target {
                self.value.display_lock.confirmed += 1;
            } else {
                self.value.display_lock.missed += 1;
            }
        }
        if let Some(trace) = &self.trace {
            trace.record("dxgi_scanout", display_qpc, frame.sequence, frame.previous, u64::from(sample.present_id));
        }
        let latency = frame_age(now, frame.arrival, display_qpc, qpc, frequency)?;
        self.add(Stage::Display, latency);
        match frame.kind {
            FrameKind::Original => {
                let delay = Duration::from_secs_f64((display_qpc - submitted_at) as f64 / frequency as f64);
                let filtered = self.scanout_delay(now).map_or(delay, |previous| (previous * 7 + delay) / 8);
                self.scanout_delay = Some((now, filtered));
                self.value.scanout.original_frames += 1;
                self.original_display.add(latency.as_secs_f64() * 1000.0);
                self.live.display.push(latency.as_secs_f64() * 1000.0);
                Some(latency)
            }
            FrameKind::Generated => {
                self.value.scanout.generated_frames += 1;
                if let Some(ready) = frame.generation_ready
                    && let Some(age) = frame_age(now, ready, display_qpc, qpc, frequency)
                {
                    self.generated_display.add(age.as_secs_f64() * 1000.0);
                }
                None
            }
            FrameKind::Held => None,
        }
    }

    fn dashboard_series(&mut self) -> impl Iterator<Item = &mut Series> {
        // Totals already have live meters. The full report still retains all
        // session samples, but only dashboard passes need a recent window.
        self.stages
            .iter_mut()
            .enumerate()
            .filter(|(i, _)| ![Stage::Alignment, Stage::Present, Stage::Display].iter().any(|s| *s as usize == *i))
            .map(|(_, series)| series)
            .chain([&mut self.reflex_sleep])
    }

    pub fn set_dashboard(&mut self, enabled: bool) {
        if self.reflex_sleep.dashboard.is_some() == enabled {
            return;
        }
        self.input_counts.clear();
        for series in self.dashboard_series() {
            series.dashboard = enabled.then(Recent::default);
        }
    }

    pub fn live_snapshot(&mut self) -> Snapshot {
        let now = Instant::now();
        self.value.live_ms = self.live.medians(now, &mut self.live_scratch);
        let (fps, low, details) = self.output_displayed.rates(now, &mut self.live_scratch);
        // Windowed presentation can lose many display receipts. For the UI
        // only, measure the same low on individually timed submissions. Keep
        // the two histories separate and never infer timings for batch presents.
        let (submitted, submit_low, _) =
            if low.is_none() { self.output_submitted.rates(now, &mut self.live_scratch) } else { Default::default() };
        self.value.live_submit_low = submit_low;
        if fps.is_some() && self.output_displayed.0.len() >= 20 {
            self.value.live_output = (fps, low, false);
            self.value.live_pacing = details;
        } else {
            self.value.live_output = (submitted, None, true);
            self.value.live_pacing = PacingDetails::default();
        }
        if let Some(trace) = &self.trace {
            let at = trace.instant(now);
            for (event, reading) in [("display_low_milli_fps", low), ("display_frame_low_milli_fps", details.frame_low)]
            {
                if let Some(fps) = reading {
                    trace.record(event, at, self.value.displayed, None, (fps * 1000.).round() as u64);
                }
            }
        }
        let mut report = self.value.clone();
        report.sampled_at = Some(now);
        if self
            .refresh_clock
            .observed
            .is_none_or(|(at, _)| now.saturating_duration_since(at) > Duration::from_millis(500))
        {
            report.display_refresh_hz = None;
        }
        if self.reflex_sleep.dashboard.is_some() {
            let (captured, unique) = (report.captured, report.unique);
            self.input_counts.push_back((now, captured, unique));
            self.input_counts.retain(|(at, _, _)| now.duration_since(*at) <= Duration::from_secs(2));
            report.live_input = self.input_counts.front().and_then(|&(at, c, u)| {
                let seconds = (now - at).as_secs_f64();
                (seconds >= 0.5)
                    .then(|| [captured.saturating_sub(c) as f64 / seconds, unique.saturating_sub(u) as f64 / seconds])
            });
            let scratch = &mut self.live_scratch;
            report.stages = std::array::from_fn(|i| self.stages[i].recent(now, scratch).map(p50_p95));
            report.reflex.sleep_ms = self.reflex_sleep.recent(now, scratch);
        }
        report
    }

    // The on-screen meters only use recent samples. Sort the longer histories
    // once, after presentation stops, for the diagnostic board and JSON report.
    pub fn snapshot(&mut self) -> Snapshot {
        let mut report = self.live_snapshot();
        let elapsed = self.started.elapsed().as_secs_f64().max(0.001);
        report.capture_fps = report.captured as f64 / elapsed;
        report.unique_fps = report.unique as f64 / elapsed;
        report.present_fps = report.presented as f64 / elapsed;
        (report.scanout.observed_fps, report.display_fps, report.low_fps) = self.display.rates();
        let scratch = &mut self.live_scratch;
        report.original_submit_ms = self.original_submit.tails(scratch);
        report.scanout.original_ms = self.original_display.tails(scratch);
        report.scanout.generated_ready_ms = self.generated_display.tails(scratch);
        report.reflex.sleep_ms = self.reflex_sleep.tails(scratch);
        report.stages = std::array::from_fn(|index| self.stages[index].tails(scratch).map(p50_p95));
        report.intervals = self.intervals.tails(scratch).map(p50_p95);
        report
    }
}

#[cfg(test)]
mod tests;
