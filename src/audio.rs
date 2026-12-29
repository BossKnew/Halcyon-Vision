mod capture_sync;
mod wasapi;

use capture_sync::{CaptureSync, interpolate};
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};
pub(crate) use wasapi::{AudioWorker, Source, endpoints};
use windows_core::GUID;

pub(crate) const SAMPLE_RATE: u32 = 48_000;
const INITIAL_COMPENSATION: Duration = Duration::from_millis(150);
pub(crate) const INITIAL_HISTORY: f64 = 0.250;
const CLOCK_DISCONTINUITY: f64 = 0.250;
type Stereo = [f32; 2];

#[derive(Clone, Debug)]
pub(crate) struct Endpoint {
    pub id: String,
    pub name: String,
    container: Option<GUID>,
}

pub(crate) fn matched_endpoint(endpoints: &[Endpoint], container: Option<GUID>, name: &str) -> Option<String> {
    let normalize = |text: &str| {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let model = normalize(name);
    let unique = |mut candidates: Vec<&Endpoint>| -> Option<String> {
        if candidates.len() == 1 {
            return Some(candidates[0].id.clone());
        }
        if model.len() >= 4 {
            let needle = format!(" {model} ");
            candidates.retain(|endpoint| format!(" {} ", normalize(&endpoint.name)).contains(&needle));
            if candidates.len() == 1 {
                return Some(candidates[0].id.clone());
            }
        }
        None
    };
    let matching: Vec<_> =
        endpoints.iter().filter(|endpoint| container.is_some() && endpoint.container == container).collect();
    if !matching.is_empty() {
        return unique(matching);
    }
    let needle = format!(" {model} ");
    let by_name = endpoints
        .iter()
        .filter(|endpoint| model.len() >= 4 && format!(" {} ", normalize(&endpoint.name)).contains(&needle))
        .collect();
    unique(by_name)
}

pub(crate) struct Packet {
    pub time: f64,
    pub rate: u32,
    pub frames: Vec<Stereo>,
    pub discontinuity: bool,
}

pub(crate) fn pcm_channel() -> (SyncSender<Packet>, Receiver<Packet>) {
    sync_channel(16)
}

#[derive(Clone, Default)]
pub(crate) struct AudioReport {
    pub normal_period: bool,
    pub estimated_clock: bool,
    pub buffer_resets: u64,
    pub dropped_packets: u64,
    pub delay_ms: Option<f64>,
    pub video_delay_ms: Option<f64>,
    pub av_offset_ms: Option<f64>,
    pub av_offset_p95_abs_ms: Option<f64>,
    pub av_offset_samples: u64,
    pub input_frames: u64,
    pub played_frames: u64,
    pub underrun_frames: u64,
    pub stream_reopens: u64,
    pub buffer_frames: u32,
    pub queue_target_frames: u32,
    pub empty_wakes: u64,
    pub requested_period_frames: Option<u32>,
    pub device_period_frames: u32,
    pub file_prefetch_ms: Option<f64>,
    pub embedded_clock_locked: Option<bool>,
    pub embedded_correction_ms: Option<f64>,
    pub uncompensated_ms: Option<f64>,
    pub compensation_limit_ms: Option<f64>,
    pub history_limit_ms: Option<f64>,
    pub error: String,
}

#[derive(Default)]
pub(crate) struct AvSync {
    pub recorder: Mutex<Option<SyncSender<Packet>>>,
    delay_us: AtomicU64,
    file_work_us: AtomicU64,
    pub report: Mutex<AudioReport>,
    estimated_video: AtomicU64,
    excess_us: AtomicU64,
    demand_us: AtomicU64,
    limit_us: AtomicU64,
    history_us: AtomicU64,
}

// Keep PCM history distinct from the WASAPI device buffer. Growing history
// must never force the endpoint to queue more audio or alter its clock.
struct HistoryBudget {
    file: bool,
    period: f64,
    buffer: f64,
    jitter: f64,
    last: Instant,
    limit: f64,
    seconds: f64,
}

impl HistoryBudget {
    fn new(file: bool, period: u32, buffer: u32, now: Instant) -> Self {
        Self {
            file,
            period: period as f64 / SAMPLE_RATE as f64,
            buffer: buffer as f64 / SAMPLE_RATE as f64,
            jitter: 0.,
            last: now,
            limit: INITIAL_COMPENSATION.as_secs_f64(),
            seconds: INITIAL_HISTORY,
        }
    }

    fn update(&mut self, sync: &AvSync, now: Instant, padding: u32) -> f64 {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        if self.period > 0. {
            let gap = (elapsed - self.period).clamp(0., self.buffer);
            let spare = padding as f64 / SAMPLE_RATE as f64;
            self.jitter = (self.jitter - elapsed * 0.04).max(gap).max((self.period - spare).max(0.));
            let margin = self.buffer + 2. * self.period + self.jitter;
            let needed = sync.demand_us.load(Ordering::Relaxed) as f64 / 1e6;
            // Playback may schedule video early. Capture cannot, so avoid
            // accumulating interactive latency under sustained overload.
            let (ceiling, capacity) = if self.file { (0.45, 0.65) } else { (0.30, 0.45) };
            let target = (needed + self.period).clamp(0.15, ceiling);
            let release = elapsed.min(self.period * 2.) * 0.10;
            self.limit = target.max(self.limit - release).min((capacity - margin).max(0.15));
            let reserve = if self.file { margin.max(self.period * 4.) } else { margin };
            let history = (self.limit + reserve).clamp(INITIAL_HISTORY, capacity);
            self.seconds = history.max(self.seconds - release);
        }
        sync.history_us.store((self.seconds * 1e6).ceil() as u64, Ordering::Relaxed);
        sync.limit_us.store((self.limit * 1e6).round() as u64, Ordering::Relaxed);
        self.seconds
    }
}

impl AvSync {
    fn limit(&self) -> Duration {
        Duration::from_micros(self.limit_us.load(Ordering::Relaxed)).max(INITIAL_COMPENSATION)
    }

    pub fn history_seconds(&self) -> f64 {
        (self.history_us.load(Ordering::Relaxed) as f64 / 1e6).max(INITIAL_HISTORY)
    }

    pub fn snapshot(&self) -> AudioReport {
        let mut report = self.report.lock().unwrap().clone();
        report.estimated_clock |= self.estimated_video.load(Ordering::Relaxed) != 0;
        report.compensation_limit_ms = Some(self.limit().as_secs_f64() * 1000.);
        report.history_limit_ms = Some(self.history_seconds() * 1000.);
        report.uncompensated_ms = self.excess_us.load(Ordering::Relaxed).checked_sub(1).map(|us| us as f64 / 1000.0);
        report
    }

    fn set_delay(&self, delay: Option<Duration>) {
        let micros = delay.map_or(0, |delay| delay.min(self.limit()).as_micros() as u64 + 1);
        self.delay_us.store(micros, Ordering::Relaxed);
        if delay.is_none() {
            self.file_work_us.store(0, Ordering::Relaxed);
            self.excess_us.store(0, Ordering::Relaxed);
            self.demand_us.store(0, Ordering::Relaxed);
        }
    }

    // The file scheduler can move decoding earlier to cover real work. It cannot
    // shorten a wait for a provider-controlled presentation slot by doing so.
    pub fn file_video_delay(&self) -> Option<f64> {
        self.file_work_us
            .load(Ordering::Relaxed)
            .checked_sub(1)
            .map(|us| us as f64 / 1e6)
            .or_else(|| self.video_delay())
    }

    pub fn video_delay(&self) -> Option<f64> {
        self.delay_us.load(Ordering::Relaxed).checked_sub(1).map(|us| us as f64 / 1e6)
    }

    pub fn error(&self, message: impl Into<String>) {
        let mut report = self.report.lock().unwrap();
        report.error = message.into();
        report.delay_ms = None;
        report.video_delay_ms = None;
        report.av_offset_ms = None;
        report.av_offset_p95_abs_ms = None;
    }
}

pub(crate) struct FileClock {
    audio_delay: AtomicU64,
    video_release_delay: AtomicU64,
}

impl FileClock {
    pub fn new(delay: Duration) -> Self {
        Self { audio_delay: delay.as_secs_f64().to_bits().into(), video_release_delay: 0.into() }
    }

    pub fn audio_delay(&self) -> f64 {
        f64::from_bits(self.audio_delay.load(Ordering::Relaxed))
    }

    fn set_audio_delay(&self, delay: f64) {
        self.audio_delay.store(delay.to_bits(), Ordering::Relaxed);
    }

    pub fn set_video_release_delay(&self, delay: f64) {
        self.video_release_delay.store(delay.to_bits(), Ordering::Relaxed);
    }

    fn video_release_delay(&self) -> f64 {
        f64::from_bits(self.video_release_delay.load(Ordering::Relaxed))
    }
}

#[derive(Default)]
pub(crate) struct VideoDelay {
    estimates: VecDeque<Duration>,
    file_work: VecDeque<Duration>,
    displayed: VecDeque<Duration>,
    last_display: Option<Instant>,
    last_observation: Option<Instant>,
    smoothed: Option<Duration>,
}

impl VideoDelay {
    pub fn reset_samples(&mut self) {
        // A swap chain change invalidates display observations while audio keeps playing.
        self.estimates.clear();
        self.file_work.clear();
        self.displayed.clear();
        self.last_display = None;
    }

    fn median(values: &VecDeque<Duration>) -> Option<Duration> {
        let mut sorted = [Duration::ZERO; 5];
        let sorted = &mut sorted[..values.len()];
        for (target, &value) in sorted.iter_mut().zip(values) {
            *target = value;
        }
        sorted.sort_unstable();
        sorted.get(sorted.len() / 2).copied()
    }

    pub fn observe_present(&mut self, sync: &AvSync, now: Instant, submitted: Duration, file_lead: Option<Duration>) {
        // Keep the full latency (including XeLL) in WASAPI and user-facing reports.
        self.observe(sync, now, Some(submitted), None);
        if let Some(lead) = file_lead {
            if self.file_work.len() == 5 {
                self.file_work.pop_front();
            }
            self.file_work.push_back(lead.min(sync.limit()));
            let work = Self::median(&self.file_work).unwrap();
            sync.file_work_us.store(work.as_micros() as u64 + 1, Ordering::Relaxed);
        } else if !self.file_work.is_empty() || sync.file_work_us.load(Ordering::Relaxed) != 0 {
            self.file_work.clear();
            sync.file_work_us.store(0, Ordering::Relaxed);
        }
    }

    pub fn observe(&mut self, sync: &AvSync, now: Instant, submitted: Option<Duration>, displayed: Option<Duration>) {
        if submitted.is_none() && displayed.is_none() {
            return;
        }
        let interval = self.last_observation.map(|last| now.saturating_duration_since(last));
        if interval.is_some_and(|elapsed| elapsed > Duration::from_millis(500)) {
            *self = Self::default();
        }
        self.last_observation = Some(now);
        let add = |values: &mut VecDeque<Duration>, value: Duration| {
            if values.len() == 5 {
                values.pop_front();
            }
            values.push_back(value);
        };
        if let Some(submitted) = submitted {
            add(&mut self.estimates, submitted);
        }
        if let Some(displayed) = displayed {
            if self.last_display.is_some_and(|last| now - last > Duration::from_millis(500)) {
                self.displayed.clear();
            }
            add(&mut self.displayed, displayed);
            self.last_display = Some(now);
        }
        let values = if self.last_display.is_some_and(|last| now - last <= Duration::from_millis(500)) {
            &self.displayed
        } else {
            if self.last_display.is_some() {
                sync.estimated_video.store(1, Ordering::Relaxed);
            }
            &self.estimates
        };
        let median = Self::median(values);
        // Distinguish the unserved delay from the bounded compensation clock.
        let ceiling = sync.limit();
        sync.demand_us.store(median.map_or(0, |d| d.as_micros() as u64), Ordering::Relaxed);
        let excess = median.map_or(0, |d| d.saturating_sub(ceiling).as_micros() as u64 + 1);
        sync.excess_us.store(excess, Ordering::Relaxed);
        let target = median.map(|delay| delay.min(ceiling));
        self.smoothed = target.map(|target| {
            self.smoothed.map_or(target, |previous| {
                let limit = interval.unwrap_or_default() / 4;
                target.clamp(previous.saturating_sub(limit), previous + limit)
            })
        });
        sync.set_delay(self.smoothed);
    }

    pub fn lost(&mut self, sync: &AvSync) {
        *self = Self::default();
        sync.set_delay(None);
    }
}

// Accumulate a fixed time span, independent of the driver's packet length.
// The regression is anchored to the first local sample to avoid QPC cancellation.
#[derive(Default)]
struct OffsetWindow {
    first: f64,
    first_video_pts: i64,
    samples: u32,
    t: f64,
    tt: f64,
    x: f64,
    xx: f64,
    tx: f64,
}

impl OffsetWindow {
    fn observe(&mut self, now: f64, video_pts: i64, offset: f64) -> Option<(f64, bool)> {
        if self.samples == 0 {
            self.first = now;
            self.first_video_pts = video_pts;
        }
        let t = now - self.first;
        self.samples += 1;
        self.t += t;
        self.tt += t * t;
        self.x += offset;
        self.xx += offset * offset;
        self.tx += t * offset;
        if t < 0.300 {
            return None;
        }

        let n = self.samples as f64;
        let mean = self.x / n;
        let jitter = (self.xx / n - mean * mean).max(0.).sqrt();
        let drift = (self.tx - mean * self.t) / (self.tt - self.t * self.t / n).max(1e-9);
        let usable = self.samples >= 4 && video_pts > self.first_video_pts && jitter <= 0.006 && drift.abs() <= 0.020;
        *self = Self::default();
        Some((mean, usable))
    }
}

#[derive(Default)]
pub(crate) struct EmbeddedClock {
    window: OffsetWindow,
    previous: Option<(f64, i64, f64)>,
    target: Option<f64>,
    correction: f64,
}

impl EmbeddedClock {
    pub fn stable(&self) -> bool {
        self.target.is_some()
    }
    pub fn correction_ms(&self) -> f64 {
        self.correction * 1000.0
    }

    pub fn packet_time(&mut self, arrival_start: f64, pts: i64, video: Option<(i64, f64)>) -> f64 {
        // Both absolute PTS epochs may be arbitrary. Only accept a reproducible
        // difference within the history available to the capture mixer.
        let last = self.previous.take();
        let dt = last.map_or(0., |(time, _, _)| arrival_start - time);
        let sample = video.and_then(|(vpts, arrived)| {
            let offset = (arrived - arrival_start) + pts.checked_sub(vpts)? as f64 / 1e7;
            ((arrived - arrival_start).abs() < CLOCK_DISCONTINUITY / 2. && offset.abs() < CLOCK_DISCONTINUITY / 2.)
                .then_some((vpts, offset))
        });
        if let Some((vpts, offset)) = sample {
            if let Some((_, prior_pts, prior_offset)) = last
                && (dt <= 0.
                    || dt >= CLOCK_DISCONTINUITY
                    || pts <= prior_pts
                    || ((pts as f64 - prior_pts as f64) / 1e7 - dt).abs() > 0.050
                    || (offset - prior_offset).abs() > 0.025)
            {
                self.window = OffsetWindow::default();
                self.target = None;
            }
            self.previous = Some((arrival_start, pts, offset));
            if let Some((mean, usable)) = self.window.observe(arrival_start, vpts, offset) {
                self.target = usable.then_some(mean);
            }
        } else {
            self.window = OffsetWindow::default();
            self.target = None;
        }
        // Move more slowly than Timeline's packet correction. Even a stable
        // large offset or a loss of lock must not cause a queue reset.
        if dt >= CLOCK_DISCONTINUITY {
            self.correction = 0.;
        }
        let step = if dt > 0. { (dt * 0.02).min(0.0001) } else { 0.0001 };
        self.correction += (self.target.unwrap_or(0.) - self.correction).clamp(-step, step);
        arrival_start + self.correction
    }
}

#[derive(Default)]
struct Timeline {
    resets: u64,
    estimated_clock: bool,
    frames: VecDeque<Stereo>,
    head: f64,
    rate: u32,
    cursor: Option<f64>,
    timing_floor: f64,
    gain: f32,
    file: bool,
    capture_sync: CaptureSync,
    history_seconds: f64,
}

#[derive(Default)]
struct Rendered {
    frames: u64,
    delay_ms: Option<f64>,
}

impl Timeline {
    fn push(&mut self, packet: Packet) {
        self.push_frames(packet.time, packet.rate, packet.discontinuity, packet.frames.into_iter());
    }

    fn push_frames(
        &mut self,
        time: f64,
        rate: u32,
        discontinuity: bool,
        samples: impl ExactSizeIterator<Item = Stereo>,
    ) {
        let count = samples.len();
        if count == 0 {
            return;
        }
        let tail = self.head + self.frames.len() as f64 / f64::from(rate);
        let residual = time - tail;
        if self.frames.is_empty() || rate != self.rate || discontinuity || residual.abs() > 0.050 {
            if !self.frames.is_empty() {
                self.resets += 1;
            }
            self.frames.clear();
            self.head = time;
            self.rate = rate;
            self.cursor = None;
            self.timing_floor = 0.0;
            self.gain = 0.0;
            self.capture_sync = CaptureSync::default();
        } else if !self.file {
            // Follow capture-clock drift while filtering packet delivery jitter.
            self.head += (residual * 0.025).clamp(-0.00012, 0.00012);
        }
        let capacity = (f64::from(self.rate) * self.history_seconds.max(INITIAL_HISTORY)) as usize;
        let frames = count.min(capacity);
        let trim = (self.frames.len() + frames).saturating_sub(capacity);
        self.frames.drain(..trim);
        let removed = trim + count - frames;
        if removed != 0 {
            self.resets += 1;
        }
        self.head += removed as f64 / f64::from(self.rate);
        self.cursor = self.cursor.map(|cursor| cursor - removed as f64);
        self.frames.extend(samples.skip(count - frames));
    }

    fn render(&mut self, play_time: f64, delay: Option<f64>, output: &mut [Stereo]) -> Rendered {
        output.fill([0.0; 2]);
        let Some(delay) = delay.filter(|_| self.frames.len() > 1) else {
            self.cursor = None;
            self.gain = 0.0;
            self.capture_sync = CaptureSync::default();
            return Rendered::default();
        };
        let rate = f64::from(self.rate);
        let end = (self.frames.len() - 1) as f64;
        let tail = self.head + end / rate;
        if play_time - tail > self.history_seconds.max(INITIAL_HISTORY) {
            self.frames.clear();
            return Rendered::default();
        }
        let step = rate / f64::from(SAMPLE_RATE);
        let mut splice = None;
        let cursor = if self.file {
            // Map file timestamps onto the output clock once. Keep the nominal sample rate
            // through display changes and let the cursor pass the end of the decoded audio.
            self.cursor.unwrap_or((play_time - delay - self.head) * rate)
        } else {
            // The newest capture packet and the output buffer set the minimum attainable latency.
            let output_span = output.len() as f64 / f64::from(SAMPLE_RATE);
            let floor = play_time + output_span + 0.002 - tail;
            self.timing_floor = floor.max(self.timing_floor - output_span * 0.04).max(0.0);
            let target = (play_time - delay.max(self.timing_floor) - self.head) * rate;
            self.cursor
                .filter(|&cursor| cursor >= 0.0 && cursor < end)
                .filter(|&cursor| {
                    splice = self.capture_sync.splice(&self.frames, cursor, target, step, output.len());
                    splice.is_some() || cursor + output.len().saturating_sub(1) as f64 * step < end
                })
                .unwrap_or_else(|| {
                    self.capture_sync = CaptureSync::default();
                    self.gain = 0.0;
                    target
                })
        };
        let delay_ms = (play_time - self.head - cursor / rate) * 1000.0;
        let mut frames = 0;
        let (shift, fade) = splice.map_or((0.0, 0), |splice| (splice.shift, splice.fade));
        let limit = if self.file { self.frames.len() as f64 } else { end };
        for (index, sample) in output.iter_mut().enumerate() {
            let position = cursor + index as f64 * step;
            let shifted = position + shift;
            if shifted >= 0.0 && shifted < limit {
                let mut stereo = interpolate(&self.frames, shifted);
                if index < fade {
                    let old = interpolate(&self.frames, position);
                    let phase = index as f32 / (fade - 1) as f32;
                    let blend = phase * phase * (3.0 - 2.0 * phase);
                    for channel in 0..2 {
                        stereo[channel] = old[channel] + (stereo[channel] - old[channel]) * blend;
                    }
                }
                self.gain = (self.gain + 1.0 / 240.0).min(1.0);
                *sample = stereo.map(|value| value * self.gain);
                frames += 1;
            } else {
                self.gain = 0.0;
            }
        }
        self.cursor = Some(cursor + output.len() as f64 * step + shift);
        Rendered { frames, delay_ms: (frames > 0).then_some(delay_ms) }
    }
}

pub(crate) fn qpc_now() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceCounter(value: *mut i64) -> i32;
    }
    let mut value = 0;
    unsafe {
        QueryPerformanceCounter(&mut value);
    }
    value as u64
}

pub(crate) fn qpc_frequency() -> u64 {
    use std::sync::OnceLock;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceFrequency(value: *mut i64) -> i32;
    }
    static FREQUENCY: OnceLock<u64> = OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let mut value = 0;
        unsafe {
            QueryPerformanceFrequency(&mut value);
        }
        value as u64
    })
}

pub(crate) fn host_time() -> f64 {
    qpc_now() as f64 / qpc_frequency() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_capture_keeps_samples_after_buffer_release_and_appends_silence() {
        let mut timeline = Timeline::default();
        let mut packet = [[0.25, -0.25], [0.5, -0.5]];
        timeline.push_frames(1.0, SAMPLE_RATE, false, packet.iter().copied());
        packet.fill([1.0, 1.0]);
        let next = 1.0 + 2.0 / f64::from(SAMPLE_RATE);
        timeline.push_frames(next, SAMPLE_RATE, false, std::iter::repeat_n([0.0; 2], 2));
        assert_eq!(timeline.frames, [[0.25, -0.25], [0.5, -0.5], [0.0; 2], [0.0; 2]]);
    }

    #[test]
    fn video_delay_uses_real_display_samples_and_ignores_clock_epoch_jumps() {
        let sync = AvSync::default();
        let mut estimate = VideoDelay::default();
        let now = Instant::now();
        for (index, ms) in [40, 42, 600, 39, 41].into_iter().enumerate() {
            estimate.observe(
                &sync,
                now + Duration::from_millis(index as u64 * 16),
                Some(Duration::from_millis(10)),
                Some(Duration::from_millis(ms)),
            );
        }
        assert_eq!(sync.video_delay(), Some(0.041));
        estimate.observe(&sync, now + Duration::from_millis(70), None, None);
        assert_eq!(sync.video_delay(), Some(0.041));
        let mut clock = EmbeddedClock::default();
        for i in 0..60 {
            let arrival = 150.0 + f64::from(i) * 0.01;
            assert_eq!(clock.packet_time(arrival, 9_000_000_000, Some((0, arrival))), arrival);
        }
        assert!(!clock.stable());
        for i in 0..300 {
            let arrival = 151.0 + i as f64 * 0.01;
            let corrected = clock.packet_time(arrival, i * 100000, Some((i * 100000, arrival + 0.021)));
            if i < 30 {
                assert_eq!(corrected, arrival);
            }
            if i > 250 {
                assert!((corrected - arrival - 0.021).abs() < 1e-6);
            }
        }
        assert!(clock.stable());
        estimate.lost(&sync);
        assert_eq!(sync.video_delay(), None);
    }

    #[test]
    fn endpoint_budget_extends_history_without_changing_the_clock() {
        let start = Instant::now();
        for file in [false, true] {
            let sync = AvSync::default();
            let mut budget = HistoryBudget::new(file, 480, 1152, start);
            let mut delay = VideoDelay::default();
            for i in 1..=100 {
                let now = start + Duration::from_millis(i * 10);
                delay.observe(&sync, now, None, Some(Duration::from_millis(370)));
                budget.update(&sync, now, 0);
            }
            assert!(
                sync.history_seconds() > INITIAL_HISTORY && sync.history_seconds() <= if file { 0.65 } else { 0.45 }
            );
            assert_eq!(sync.snapshot().uncompensated_ms, Some(if file { 0. } else { 70. }));
            assert!(sync.video_delay().unwrap() <= sync.limit().as_secs_f64());
            for i in 101..=550 {
                let now = start + Duration::from_millis(i * 10);
                delay.observe(&sync, now, None, Some(Duration::from_millis(35)));
                budget.update(&sync, now, 600);
            }
            assert_eq!(sync.history_seconds(), INITIAL_HISTORY);
            assert_eq!(sync.limit(), INITIAL_COMPENSATION);
        }
    }

    #[test]
    fn compensation_reports_latency_beyond_the_audio_ceiling() {
        let sync = AvSync::default();
        let mut delay = VideoDelay::default();
        delay.observe(&sync, Instant::now(), None, Some(Duration::from_millis(213)));
        assert_eq!(sync.video_delay(), Some(0.150));
        assert_eq!(sync.snapshot().uncompensated_ms, Some(63.));
        delay.lost(&sync);
        assert_eq!(sync.snapshot().uncompensated_ms, None);
    }

    #[test]
    fn embedded_clock_uses_time_not_packet_count_and_slews_both_directions() {
        for ms in [5, 10, 20, 40] {
            let mut clock = EmbeddedClock::default();
            let mut locked = None;
            let mut previous = 0.0;
            for i in 0..1800 {
                let pts = i * ms * 10000;
                let t = 10.0 + pts as f64 / 1e7;
                let offset = if i < 800 { 0.061 } else { -0.018 };
                let corrected = clock.packet_time(t, pts, Some((pts, t + offset))) - t;
                assert!((corrected - previous).abs() < 0.00011);
                if clock.stable() {
                    locked.get_or_insert(t - 10.0);
                }
                if i == 800 {
                    assert!(!clock.stable());
                }
                if i == 799 || i == 1799 {
                    assert!((corrected - offset).abs() < 1e-6);
                }
                previous = corrected;
            }
            assert!((0.299..0.345).contains(&locked.unwrap()));
            clock.packet_time(100., 1, None);
            assert!(!clock.stable());
        }
    }

    #[test]
    fn embedded_clock_rejects_jitter_drift_and_stale_video() {
        for case in 0..3 {
            let mut clock = EmbeddedClock::default();
            for i in 0..150 {
                let t = i as f64 * 0.01;
                let pts = i * 100000;
                let offset = match case {
                    0 => (i % 2) as f64 * 0.020,
                    1 => t * 0.05,
                    _ => 0.01,
                };
                let video = if case == 2 { (0, 0.) } else { (pts, t + offset) };
                assert_eq!(clock.packet_time(t, pts, Some(video)), t);
                assert!(!clock.stable());
            }
        }
    }

    #[test]
    fn file_clock_excludes_pacing_wait_but_audio_reports_full_delay() {
        let sync = AvSync::default();
        let mut estimate = VideoDelay::default();
        let now = Instant::now();
        for i in 0..18 {
            let wait = Duration::from_millis(i * 3);
            estimate.observe_present(
                &sync,
                now + Duration::from_millis(i * 33),
                wait + Duration::from_millis(21),
                Some(Duration::from_millis(21)),
            );
            assert_eq!(sync.file_video_delay(), Some(0.021));
        }
        assert!(sync.video_delay().unwrap() > 0.060);
        estimate.reset_samples();
        estimate.observe_present(&sync, now + Duration::from_millis(610), Duration::from_millis(45), None);
        assert_eq!(sync.file_video_delay(), sync.video_delay());
        estimate.lost(&sync);
        assert_eq!(sync.file_video_delay(), None);
    }

    #[test]
    fn display_reset_keeps_audio_playing_while_new_timing_samples_arrive() {
        let sync = AvSync::default();
        let mut estimate = VideoDelay::default();
        let now = Instant::now();
        estimate.observe(&sync, now, None, Some(Duration::from_millis(50)));
        estimate.reset_samples();
        assert_eq!(sync.video_delay(), Some(0.050));
        estimate.observe(&sync, now + Duration::from_millis(16), Some(Duration::from_millis(22)), None);
        assert_eq!(sync.video_delay(), Some(0.046));
        estimate.observe(&sync, now + Duration::from_millis(32), None, Some(Duration::from_millis(60)));
        assert_eq!(sync.video_delay(), Some(0.050));
    }

    #[test]
    fn file_audio_uses_the_nominal_rate_and_does_not_repeat_the_tail() {
        for rate in [44_100, SAMPLE_RATE] {
            let mut timeline = Timeline { file: true, ..Default::default() };
            timeline.push(Packet {
                time: 1.0,
                rate,
                frames: vec![[0.25, -0.25]; (rate / 20) as usize],
                discontinuity: false,
            });
            let mut output = [[0.0; 2]; 480];
            for block in 0..5 {
                let estimate = if block < 2 { 0.125 } else { 0.156 };
                let played = timeline.render(1.125 + f64::from(block) * 0.01, Some(estimate), &mut output);
                assert_eq!(played.frames, 480);
                assert!((timeline.cursor.unwrap() - f64::from((block + 1) * rate) / 100.0).abs() < 1e-6);
            }
            for silence in 5..15 {
                assert_eq!(timeline.render(1.125 + f64::from(silence) * 0.01, Some(0.125), &mut output).frames, 0);
                assert!(output.iter().all(|sample| *sample == [0.0; 2]));
            }
        }
    }

    #[test]
    fn audio_tracks_video_delay_across_clock_drift_and_keeps_a_bounded_queue() {
        let mut timeline = Timeline::default();
        let mut output = [[0.0; 2]; 480];
        let mut playing = 0;
        for i in 0..3_000 {
            let time = 10.0 + f64::from(i) * 0.010_003;
            timeline.push(Packet { time, rate: SAMPLE_RATE, frames: vec![[0.25, -0.25]; 480], discontinuity: false });
            let delay = if i < 1500 { 0.034 } else { 0.067 };
            let stats = timeline.render(10.0 + f64::from(i) * 0.01 + 0.024, Some(delay), &mut output);
            assert!(timeline.frames.len() <= 12_000);
            if i > 20 {
                assert_eq!(stats.frames, 480);
                assert_eq!(output[0], [0.25, -0.25]);
                assert_eq!(output[479], [0.25, -0.25]);
                if !(1500..1700).contains(&i) {
                    assert!((stats.delay_ms.unwrap() - delay * 1000.0).abs() < 6.0);
                }
                playing += stats.frames;
            }
        }
        assert!(playing > 1_400_000);
        assert_eq!(timeline.render(41.0, None, &mut output).frames, 0);
        assert!(output.iter().all(|&sample| sample == [0.0; 2]));
    }

    #[test]
    fn capture_audio_preserves_tone_through_delay_changes() {
        for (rate, frequency) in [(SAMPLE_RATE, 1000.0), (44_100, 1000.0), (SAMPLE_RATE, 125.0)] {
            let mut timeline = Timeline::default();
            let mut output = [[0.0_f32; 2]; 480];
            let mut previous = [0.0_f32; 2];
            let frames = rate / 100;
            let cycles_per_block = frequency / 100.0;
            for block in 0..480 {
                let samples = (0..frames)
                    .map(|frame| {
                        let angle =
                            std::f64::consts::TAU * frequency * f64::from(block * frames + frame) / f64::from(rate);
                        [(angle.sin() * 0.2) as f32, (angle.cos() * 0.2) as f32]
                    })
                    .collect();
                timeline.push(Packet {
                    time: 10.0 + f64::from(block) * 0.01,
                    rate,
                    frames: samples,
                    discontinuity: false,
                });
                let delay = if (120..300).contains(&block) { 0.064 } else { 0.037 };
                let result = timeline.render(10.02 + f64::from(block) * 0.01, Some(delay), &mut output);
                let mut phase = 0.0;
                for [left, right] in output {
                    let cross = previous[1] * left - previous[0] * right;
                    let dot = previous[0] * left + previous[1] * right;
                    phase += f64::from(cross.atan2(dot));
                    previous = [left, right];
                }
                if block > 20 {
                    assert_eq!(result.frames, 480);
                    assert!((phase / std::f64::consts::TAU - cycles_per_block).abs() < 0.04);
                }
            }
        }
    }

    #[test]
    fn capture_audio_crossfades_when_a_late_packet_shortens_the_readable_queue() {
        let mut timeline = Timeline::default();
        timeline.push(Packet { time: 1.0, rate: SAMPLE_RATE, frames: vec![[0.25, -0.25]; 960], discontinuity: false });
        timeline.cursor = Some(800.0);
        timeline.gain = 1.0;
        let mut output = [[0.0; 2]; 480];
        let result = timeline.render(1.055, Some(0.035), &mut output);
        assert_eq!(result.frames, 480);
        assert!(output.iter().all(|sample| *sample == [0.25, -0.25]));
    }

    #[test]
    fn audio_impulse_tracks_a_simulated_scanout_and_delay_changes_are_slewed() {
        let sync = AvSync::default();
        let mut video = VideoDelay::default();
        let now = Instant::now();
        video.observe(&sync, now, Some(Duration::from_millis(15)), None);
        video.observe(&sync, now + Duration::from_millis(16), None, Some(Duration::from_millis(40)));
        assert_eq!(sync.video_delay(), Some(0.019));
        for step in 2..9 {
            video.observe(&sync, now + Duration::from_millis(step * 16), None, Some(Duration::from_millis(40)));
        }
        let mut timeline = Timeline::default();
        let mut frames = vec![[0.0; 2]; 4800];
        frames[2400] = [1.0; 2];
        timeline.push(Packet { time: 1.0, rate: SAMPLE_RATE, frames, discontinuity: false });
        let mut output = [[0.0; 2]; 480];
        let rendered = timeline.render(1.085, sync.video_delay(), &mut output);
        let peak = output.iter().enumerate().max_by(|a, b| a.1[0].total_cmp(&b.1[0])).unwrap();
        assert_eq!(rendered.frames, 480);
        assert!((peak.0 as isize - 240).abs() <= 1 && peak.1[0] > 0.9);
    }

    #[test]
    fn automatic_audio_requires_an_unambiguous_card_match() {
        let container = Some(GUID::from_u128(42));
        let card = Endpoint { id: "card".into(), name: "Digital Audio (Elgato 4K Pro)".into(), container };
        let mic = Endpoint { id: "mic".into(), name: "Microphone".into(), container: None };
        assert_eq!(matched_endpoint(&[mic.clone(), card.clone()], container, "Elgato 4K Pro").as_deref(), Some("card"));
        assert_eq!(matched_endpoint(std::slice::from_ref(&card), None, "Elgato 4K Pro").as_deref(), Some("card"));
        assert_eq!(matched_endpoint(&[mic], None, "Elgato 4K Pro"), None);
        assert_eq!(matched_endpoint(&[card.clone(), card], container, "Elgato 4K Pro"), None);
    }
}
