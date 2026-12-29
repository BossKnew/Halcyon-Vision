//! Render worker and source admission. The worker owns all GPU state.
//! Scheduling builds a queue of slots and presentation retires them in order.
use crate::{
    audio::{AvSync, VideoDelay, qpc_frequency, qpc_now},
    fallbacks::Reason,
    gpu::{
        Gpu, HDR, Memc, PreparedPresent, ReflexFrame, SPATIAL, SPATIAL_UPSCALE, ScanoutSample, SourceError, Texture,
        VSR, Vfg, VfgLoad, Xess,
    },
    settings::{Backend, DedupMode, DisplaySync, NrFallback, NrModel, ReflexMode, Settings, Upscaler, WhiteBalance},
    statistics::{FrameKind, Metrics, PresentFrame, RefreshGrid, Snapshot, Stage, frame_age},
    video::{
        Cadence, CaptureFrame, Change, Feed, FixedRate, NoiseProfile, OutputTime, Sample, Selection, Signal,
        VideoFormat, display_limited, uneven_cadence,
    },
};
use std::{
    collections::VecDeque,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    rc::Rc,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, HWND, WAIT_FAILED, WAIT_OBJECT_0},
    System::Threading::{
        AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
        CreateWaitableTimerExW, SYNCHRONIZATION_SYNCHRONIZE, SetWaitableTimer, TIMER_MODIFY_STATE,
        WaitForMultipleObjects,
    },
};
use windows_core::PCWSTR;

mod adapt;
mod backend;
mod burst;
mod fractional;
mod input;
mod pacing;
mod presentation;
mod preview;
mod schedule;
use burst::BurstBudget;
use pacing::ScanoutPacer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Viewport {
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
}

pub(crate) enum Command {
    Record(Option<crate::recording::Attach>),
    Settings(Settings),
    Resize(Viewport),
    DisplayChanged,
    Dashboard(bool),
    Stop,
}

const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(250);
const BACKEND_SWITCH_SETTLE: Duration = Duration::from_millis(250);

// Compile only the selected protections before admitting the first frame
// of a new pair. Leave texture allocation to the actual input format.
fn prepare_hud(gpu: &Gpu, settings: Settings) -> Result<(), String> {
    if let Some(backend) = settings.active_backend()
        && settings.hud.flags() != 0
    {
        gpu.prepare_hud(settings.hud.flags(), backend == Backend::Xess)?;
    }
    Ok(())
}

// Unsupported SDK counts must never be clamped to another generation mode.
// Keep presenting originals and expose the unsupported request explicitly.
fn xess_supported(requested: u32, maximum: u32) -> bool {
    requested <= maximum
}

fn requires_backend_reload(current: Settings, next: Settings) -> bool {
    let backend = next.active_backend();
    current.active_backend() != backend
        || (backend == Some(Backend::Vfg) && current.quality != next.quality)
        || (backend == Some(Backend::Memc) && current.memc_preset != next.memc_preset)
        || (backend == Some(Backend::Xess) && (current.xess_multiplier > 2) != (next.xess_multiplier > 2))
}

enum NrActivation {
    Off,
    Active(NrModel),
    Restored(NrModel, String),
    Failed(String),
}

fn activate_nr(
    request: NrModel,
    previous: Option<NrModel>,
    mut create: impl FnMut(NrModel) -> Result<u32, String>,
) -> NrActivation {
    match create(request) {
        Ok(0) => NrActivation::Off,
        Ok(_) => NrActivation::Active(request),
        Err(reason) => {
            let error = format!("Preset {} · {reason}", request.preset.name());
            let Some(prior) = previous.filter(|m| *m != request) else { return NrActivation::Failed(error) };
            match create(prior) {
                Ok(0) => NrActivation::Failed(error),
                Ok(_) => NrActivation::Restored(prior, error),
                Err(retry) => NrActivation::Failed(format!("{error} / Preset {} · {retry}", prior.preset.name())),
            }
        }
    }
}

#[derive(Default)]
struct Updates {
    recording: Option<Option<crate::recording::Attach>>,
    dashboard: Option<bool>,
    settings: Option<(Settings, Instant)>,
    size: Option<Viewport>,
    display_changed: bool,
    stop: bool,
}

impl Updates {
    fn push(&mut self, command: Command, now: Instant) {
        match command {
            Command::Record(r) => self.recording = Some(r),
            Command::Settings(settings) => self.settings = Some((settings, now)),
            Command::Resize(view) => self.size = Some(view),
            Command::DisplayChanged => self.display_changed = true,
            Command::Stop => self.stop = true,
            Command::Dashboard(visible) => self.dashboard = Some(visible),
        }
    }

    fn take_settings(&mut self, current: Settings, now: Instant) -> (Option<Settings>, Option<Instant>) {
        let Some((settings, requested)) = self.settings else { return (None, None) };
        let due = requested + BACKEND_SWITCH_SETTLE;
        // Keep presenting with the current backend while GPU reload requests are changing.
        let retune_nr = current.neural_rendering
            && settings.neural_rendering
            && (current.nr_model() != settings.nr_model() || current.nr_tuning != settings.nr_tuning);
        if (requires_backend_reload(current, settings) || retune_nr) && now < due {
            return (None, Some(due));
        }
        self.settings = None;
        (Some(settings), None)
    }
}

// Try the selected D3D12 device once. Feature/model errors occur later
// and must not silently move a session to a different adapter.
fn open_adapter<T>(
    selected: u64,
    mut create: impl FnMut(u64) -> Result<T, String>,
    alternatives: impl FnOnce() -> Vec<u64>,
) -> Result<T, String> {
    let first = match create(selected) {
        Ok(device) => return Ok(device),
        Err(error) => error,
    };
    let mut tried = vec![selected];
    for other in alternatives() {
        if other == 0 || tried.contains(&other) {
            continue;
        }
        tried.push(other);
        if let Ok(device) = create(other) {
            return Ok(device);
        }
    }
    Err(first)
}

pub(crate) struct Worker {
    fallback: Option<std::sync::mpsc::SyncSender<Settings>>,
    updates: Arc<Mutex<Updates>>,
    thread: Option<JoinHandle<()>>,
    pub feed: Arc<Feed>,
    pub stats: Arc<Mutex<Snapshot>>,
}

pub(crate) struct WorkerConfig {
    pub adapter: u64,
    pub settings: Settings,
    pub process_start: Instant,
    pub simulated: bool,
    pub display_hz: Option<f64>,
}

impl Worker {
    pub fn start(window: HWND, feed: Arc<Feed>, audio_sync: Option<Arc<AvSync>>, config: WorkerConfig) -> Self {
        let WorkerConfig { adapter, settings, process_start, simulated, display_hz } = config;
        let updates = Arc::new(Mutex::new(Updates::default()));
        let incoming = updates.clone();
        let stats = Arc::new(Mutex::new(Snapshot::default()));
        let output = stats.clone();
        let (fallback, adopted) = std::sync::mpsc::sync_channel(1);
        let inbox = feed.clone();
        let window = window.0 as usize;
        let thread = thread::spawn(move || {
            let _resolution = TimerResolution::begin();
            let _playback = if inbox.file { None } else { PlaybackTask::register() };
            let result = open_adapter(
                adapter,
                |id| Gpu::on_adapter(HWND(window as _), id),
                || {
                    let mut cards = crate::gpu::adapters();
                    if settings.active_backend() == Some(Backend::Vfg)
                        || settings.neural_rendering
                        || settings.video.hdr
                        || settings.video.upscaler == Upscaler::Vsr
                    {
                        cards.sort_by_key(|card| !card.nvidia());
                    }
                    cards.into_iter().map(|card| card.luid).collect()
                },
            )
            .inspect_err(|_| inbox.decoder_unavailable())
            .and_then(|gpu| {
                let actual = gpu.adapter_id();
                let switched = actual != adapter;
                if inbox.file {
                    inbox.set_file_history(settings);
                    inbox.share_decoder_device(&gpu);
                }
                let settings = if switched {
                    // Wait only on a fallback, before creating model resources.
                    // Dropping the worker closes the channel even during startup.
                    {
                        let mut snapshot = output.lock().unwrap();
                        snapshot.adapter_id = actual;
                        snapshot.adapter_fallback = true;
                    }
                    let Ok(next) = adopted.recv() else { return Ok(()) };
                    next
                } else {
                    settings
                };
                // Compile before selecting the newest live sample. Otherwise a
                // cold PSO build biases the initial WASAPI delay by hundreds of ms.
                if !inbox.file {
                    gpu.prepare_capture_balance(settings.white_balance)?;
                } else if switched {
                    inbox.set_file_history(settings);
                }
                prepare_hud(&gpu, settings)?;
                let mut engine = Engine::new(gpu, settings, process_start, audio_sync, simulated, !inbox.file);
                engine.metrics.value.adapter_id = actual;
                engine.metrics.value.adapter_fallback = switched;
                engine.metrics.trace = inbox.trace.clone();
                if !inbox.file && _playback.is_none() {
                    engine.metrics.value.fallbacks.note(Reason::Priority);
                }
                engine.metrics.value.simulated_display_hz = display_hz;
                engine.metrics.value.tearing_supported = engine.gpu.tearing_supported();
                engine.metrics.value.display_lock.requested =
                    std::env::var_os("HALCYON_DISPLAY_LOCK").is_some_and(|value| value == "1");
                let result = engine.run(&incoming, &inbox, &output);
                engine.poll_scanout();
                engine.collect_backend_status();
                *output.lock().unwrap() = engine.metrics.snapshot();
                result
            });
            if let Err(error) = result {
                let mut stats = output.lock().unwrap();
                stats.signal = Signal::Error;
                stats.detail = error;
            }
        });
        Self { updates, thread: Some(thread), feed, stats, fallback: Some(fallback) }
    }

    pub fn adopt_adapter(&mut self, settings: Settings) {
        if let Some(sender) = self.fallback.take() {
            // Discard settings produced against the device which failed.
            self.updates.lock().unwrap().settings = None;
            let _ = sender.send(settings);
        }
    }

    pub fn send(&self, command: Command) {
        self.updates.lock().unwrap().push(command, Instant::now());
        self.feed.wake();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.fallback.take();
        self.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct TimerResolution;

struct PlaybackTask(HANDLE);

impl PlaybackTask {
    fn register() -> Option<Self> {
        let mut index = 0;
        unsafe { AvSetMmThreadCharacteristicsW(windows_core::w!("Playback"), &mut index) }.ok().map(Self)
    }
}

impl Drop for PlaybackTask {
    fn drop(&mut self) {
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}

impl TimerResolution {
    fn begin() -> Self {
        unsafe { timeBeginPeriod(1) };
        Self
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe { timeEndPeriod(1) };
    }
}

struct DeadlineTimer(Option<OwnedHandle>);

impl DeadlineTimer {
    fn new() -> Self {
        let access = SYNCHRONIZATION_SYNCHRONIZE.0 | TIMER_MODIFY_STATE.0;
        let timer =
            unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, access) };
        Self(timer.ok().map(|handle| unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }

    fn wait(
        &self,
        feed: &Feed,
        delay: Duration,
        generation: Option<HANDLE>,
        display: Option<HANDLE>,
        scanout: Option<HANDLE>,
    ) -> bool {
        if delay.is_zero() {
            return false;
        }
        let Some(input) = feed.event() else {
            thread::sleep(delay.min(Duration::from_millis(1)));
            return false;
        };
        let mut handles = [input; 5];
        let mut count = 1;
        if let Some(generation) = generation {
            handles[count] = generation;
            count += 1;
        }
        let display_index = count as u32;
        if let Some(display) = display {
            handles[count] = display;
            count += 1;
        }
        if let Some(scanout) = scanout {
            handles[count] = scanout;
            count += 1;
        }
        if let Some(timer) = &self.0 {
            let handle = HANDLE(timer.as_raw_handle());
            let due = -(delay.as_nanos().div_ceil(100) as i64);
            if unsafe { SetWaitableTimer(handle, &due, 0, None, None, false) }.is_ok() {
                handles[count] = handle;
                count += 1;
            }
        }
        let timeout = delay.as_nanos().div_ceil(1_000_000) as u32;
        let result = unsafe { WaitForMultipleObjects(&handles[..count], false, timeout) };
        if result == WAIT_FAILED {
            thread::sleep(delay.min(Duration::from_millis(1)));
        }
        display.is_some() && result.0 == WAIT_OBJECT_0.0 + display_index
    }
}

struct RealFrame {
    sequence: u64,
    pts: Duration,
    arrival: Instant,
    clock: OutputTime,
    texture: Rc<Texture>,
    vector_reference: Option<u64>,
    discontinuity: bool,
    reflex: Option<ReflexFrame>,
    xell_wait: Duration,
}

// A single scheduling decision consumes both originals and the timing
// measured during admission. Keep a pre-cut texture separate from the
// interpolation reference so the two scenes can never be blended.
struct FramePair {
    previous: Option<Rc<RealFrame>>,
    real: Rc<RealFrame>,
    prepared: Option<PreparedPresent>,
    format: VideoFormat,
    file_release: Option<Instant>,
    cut_due: Option<(Instant, Rc<RealFrame>)>,
    xess_id: Option<u32>,
    // A failed NR pass may already have cleared the active model.
    nr_active: bool,
    queue_delay: Duration,
}

struct ReflexInput {
    sequence: u64,
    folded: u8,
    inspected: Instant,
    decision: FrameDecision,
    dedup_time: Duration,
    frame: Option<ReflexFrame>,
    slept: Option<Duration>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum InputSample {
    Original,
    Folded(u8),
    Redraw,
    PacedFile { id: u32, wait: Duration },
}

#[derive(Clone)]
struct FrameDecision {
    change: Change,
    noise: NoiseProfile,
    fixed: Option<(FixedRate, Selection)>,
}

struct Slot {
    due: Instant,
    preview: Option<preview::Plan>,
    reference: Rc<RealFrame>,
    xess_id: Option<u32>,
    redraw: bool,
    previous: Option<Rc<RealFrame>>,
    fraction: f32,
    multiplier: u32,
    submitted: bool,
    cost_reported: bool,
    generation_started: Option<Instant>,
    generation_ready: Option<Instant>,
    generated: Option<Texture>,
    flow_deadline: Option<Instant>,
    competitive: Option<CompetitiveWindow>,
    locked: Option<LockedSlot>,
    prepared: Option<PreparedPresent>,
    early_permit: bool,
    refresh_paced: bool,
    source_paced: bool,
    exact_timestep: bool,
    fractional_tick: Option<Duration>,
    grid_interval: Option<Duration>,
    feedback_paced: bool,
    burst_origin: Option<Instant>,
    sync_interval: u32,
}

impl Slot {
    fn real(due: Instant, frame: Rc<RealFrame>) -> Self {
        Self {
            due,
            preview: None,
            reference: frame,
            xess_id: None,
            redraw: false,
            previous: None,
            fraction: 0.0,
            multiplier: 1,
            submitted: false,
            generated: None,
            cost_reported: false,
            generation_started: None,
            generation_ready: None,
            flow_deadline: None,
            competitive: None,
            locked: None,
            prepared: None,
            early_permit: false,
            refresh_paced: false,
            source_paced: false,
            exact_timestep: false,
            fractional_tick: None,
            grid_interval: None,
            feedback_paced: false,
            burst_origin: None,
            sync_interval: 1,
        }
    }

    fn interpolate(due: Instant, previous: Rc<RealFrame>, next: Rc<RealFrame>, fraction: f32, multiplier: u32) -> Self {
        Self { previous: Some(previous), fraction, multiplier, ..Self::real(due, next) }
    }

    fn redraw(frame: Rc<RealFrame>, xess_id: Option<u32>) -> Self {
        Self { redraw: true, xess_id, ..Self::real(Instant::now(), frame) }
    }

    fn lock_to(&mut self, locked: Option<LockedSlot>) {
        self.locked = locked;
        if let Some(target) = locked {
            self.due = target.release();
        }
    }

    fn can_start_generation(&self, now: Instant) -> bool {
        self.competitive.is_none_or(|window| now < window.deadline)
    }

    fn triple_middle(&self) -> bool {
        self.feedback_paced
            && self.multiplier == 3
            && self.burst_origin.is_some()
            && self.sync_interval == triple_interval(1)
    }

    fn waits_for_receipt(&self, multiplier: u32) -> bool {
        // At two refreshes per picture a one-tick miss leaves just one
        // refresh to learn about it before the next scheduled flip.
        self.triple_middle() || (matches!(multiplier, 2 | 4) && self.sync_interval == 2 && self.paced_tick().is_some())
    }

    fn paced_tick(&self) -> Option<Duration> {
        let tick = self.grid_interval? / self.sync_interval;
        (self.sync_interval >= 2 && self.feedback_paced).then_some(tick)
    }

    fn update_generation(&mut self, generator: &PairGenerator, now: Instant) -> Result<Option<f64>, String> {
        let Some(previous) = &self.previous else { return Ok(None) };
        if !self.submitted && self.can_start_generation(now) {
            // Collect also retires an expired job once its fence signals.
            let _ = generator.collect()?;
            // Only reuse a batch when all timesteps agree with the cached pattern.
            let cache = if self.exact_timestep { 0 } else { self.multiplier };
            self.submitted = match generator {
                PairGenerator::Vfg(vfg) => vfg.submit(
                    &previous.texture,
                    &self.reference.texture,
                    previous.sequence,
                    self.reference.sequence,
                    self.fraction,
                    cache,
                )?,
                PairGenerator::Memc(memc) => memc.submit(&previous.texture, &self.reference.texture, self.fraction)?,
            };
            if self.submitted {
                self.generation_started = Some(now);
            }
        } else if self.submitted
            && self.generated.is_none()
            && let Some((texture, millis)) = generator.collect()?
        {
            self.generated = Some(texture);
            self.generation_ready = Some(Instant::now());
            return Ok(Some(millis));
        }
        Ok(None)
    }
}

#[cfg(test)]
const PRESENT_LEAD: Duration = Duration::from_micros(2_000);
#[cfg(test)]
const AFTER_VBLANK: Duration = Duration::from_micros(550);
#[cfg(test)]
const BUSY_RETRY: Duration = Duration::from_micros(500);
#[cfg(test)]
const LOCK_CUTOFF_LEAD: Duration = Duration::from_micros(700);
const LOCK_RETRY: Duration = Duration::from_secs(1);

// With at least two refreshes per picture, live VFG can distribute the
// fractional remainder instead of reducing e.g. 30 x 3 to 60 on a 240 Hz panel.
fn fits_live_burst(multiplier: u32, period: Duration, refresh: f64) -> bool {
    (3..=4).contains(&multiplier) && period.as_secs_f64() * refresh >= f64::from(multiplier) * (2.0 - 0.018)
}

// A regular pair below the refresh ceiling can assign both pictures to the
// same measured grid. At one refresh per output keep using the DXGI permit.
fn pair_grid(period: Duration, grid: RefreshGrid) -> bool {
    let ratio = period.as_secs_f64() / grid.period.as_secs_f64();
    let span = ratio.round() as u32;
    span >= 4 && span.is_multiple_of(2) && (ratio - f64::from(span)).abs() <= 0.04
}

// One-refresh flips can turn a late 60 fps picture into a 3/1 pattern on
// fixed refresh. Let DXGI hold each frame for its whole number of refreshes.
// Preserve software pacing for non-divisors, including 90 fps at 120 Hz.
fn vfg_sync_interval(interval: Duration, refresh: f64) -> u32 {
    let ticks = interval.as_secs_f64() * refresh;
    let whole = ticks.round() as u32;
    if (2..=4).contains(&whole) && (ticks - f64::from(whole)).abs() <= 0.01 { whole } else { 1 }
}

// The explicit 60→30 sampler counts callbacks. A small PTS error must not
// change the nominal duration of every other pair.
fn half_rate_period(measured: Duration, capture: Duration) -> Duration {
    let pair = capture * 2;
    if measured.abs_diff(pair) <= capture / 8 { pair } else { measured }
}

// At 90 fps on a fixed 240 Hz panel the intermediate images land on
// refreshes 3 and 5. Sample motion at those instants as well as spacing
// the flips, so an object moving at constant speed covers equal distance
// per refresh. DXGI's interval belongs to the picture being submitted.
const THREE_ON_EIGHT: [u32; 3] = [3, 5, 8];

fn triple_interval(phase: usize) -> u32 {
    let next = THREE_ON_EIGHT.get(phase + 1).copied().unwrap_or(8 + THREE_ON_EIGHT[0]);
    next - THREE_ON_EIGHT[phase]
}

// If G1 actually took four refreshes to appear, the old G2 deadline
// could leave it visible for only one. Borrow one refresh from the
// final three, keeping both the original and the next pair on time.
fn triple_middle_release(due: Instant, tick: Duration, confirmed: Option<(Instant, Duration)>) -> Instant {
    let Some((last, span)) = confirmed else { return due };
    if span.abs_diff(tick * 4) > tick / 2 {
        return due;
    }
    (last + tick + tick / 8).clamp(due, due + tick)
}

// A late midpoint can cross a refresh while the original is still queued.
// Give it the remaining display interval, but never extend this pair past
// the next pair's carry window. Use the actual submission, not Present return.
fn follow_midpoint(
    grid: RefreshGrid,
    arrival: Instant,
    submitted: Instant,
    interval: Duration,
    cutoff: Duration,
) -> Instant {
    let tick = grid.period;
    let latch = grid.time(grid.next(submitted + cutoff.min(tick / 4)));
    (latch + interval - tick / 2).min(arrival + interval * 4 - tick / 2)
}

// Schedule the entire pair from the first phase's readiness, including the
// original. On a stable display, submit halfway between refreshes. Follow the
// previous original through small timing errors, but let source clock drift
// add or remove a refresh instead of accumulating latency.
fn burst_deadlines(
    first: Instant,
    period: Duration,
    multiplier: u32,
    previous: Option<Instant>,
    grid: Option<RefreshGrid>,
) -> [Instant; 4] {
    let mut times = std::array::from_fn(|i| first + period * i as u32 / multiplier);
    let Some(grid) = grid else { return times };
    let tick = grid.period;
    let ratio = period.as_secs_f64() / tick.as_secs_f64();
    let span = ratio.round() as u32;
    if span < 2 * multiplier || (ratio - f64::from(span)).abs() > 0.04 {
        return times;
    }

    let center = |at| grid.time(grid.next(at)) - tick / 2;
    let ideal = times[multiplier as usize - 1] + tick / 2;
    let end = previous
        .map(|last| center(last + period))
        .filter(|&predicted| predicted.max(ideal) - predicted.min(ideal) <= tick * 3 / 4)
        .unwrap_or_else(|| center(ideal));
    let ticks = previous
        .map(|last| (end.saturating_duration_since(last).as_secs_f64() / tick.as_secs_f64()).round() as u32)
        .filter(|&actual| actual.abs_diff(span) <= 1)
        .unwrap_or(span);
    // Eight refreshes give 2/2/2/2 at 4x and 3/2/3 at 3x.
    for i in 0..multiplier {
        // A ninth refresh is a source clock correction. At 4x spend it
        // before the first (most expensive) interpolation. Moving just G3
        // can crowd the following capture and delay both originals.
        let remaining = if ticks == 9 && span == 8 && multiplier == 4 {
            2 * (3 - i)
        } else {
            (ticks * (multiplier - 1 - i) + multiplier / 2) / multiplier
        };
        times[i as usize] = end - tick * remaining;
    }
    times
}

// Three pictures in four refreshes. The two interpolations represent
// half and three quarters of the motion. Hold the original for the extra
// refresh to leave room for inference. Use one common phase for
// all three flips, including when the transport drifts by 1000/1001.
fn quarter_deadlines(
    first: Instant,
    period: Duration,
    previous: Option<Instant>,
    grid: Option<RefreshGrid>,
) -> [Instant; 4] {
    let tick = period / 4;
    let step = grid.map_or(tick, |g| g.period);
    let prediction = previous.map(|t| t + step * 2).map(|t| {
        // Re-center on a new measured phase instead of accumulating nominal clock drift.
        grid.map_or(t, |g| g.time(g.next(t)) - step / 2)
    });
    // Give the compositor time to latch the first interpolation. When a
    // predicted slot is too early, move the whole group, never just G1.
    let first = if let Some(at) = prediction.filter(|&t| t + step / 4 >= first && t <= first + step) {
        at
    } else if let Some(g) = grid {
        g.time(g.next(first + step * 3 / 8)) - step / 2
    } else {
        first
    };
    [first, first + step, first + step * 2, first + step * 4]
}

fn fixed_burst(
    first: Instant,
    period: Duration,
    multiplier: u32,
    previous: Option<Instant>,
    grid: Option<RefreshGrid>,
) -> [Instant; 4] {
    let mut times = burst_deadlines(first, period, multiplier, previous, grid);
    if multiplier == 3 && grid.is_none() {
        // The interpolation fractions stay at 3/8 and 5/8 even if DXGI
        // briefly loses absolute phase. Keep the same relative spacing.
        times[0] = times[2] - period * 5 / 8;
        times[1] = times[2] - period * 3 / 8;
    }
    times
}

fn effective_sync(request: DisplaySync, tearing: bool) -> DisplaySync {
    if request == DisplaySync::Vrr && !tearing { DisplaySync::Vsync } else { request }
}

// VSync preserves the order of the pair. Count capture and upload work toward
// the first interval, but leave half a tick for a late pair to get started.
fn balanced_due(arrival: Instant, now: Instant, period: Duration, index: u32, sync: DisplaySync) -> Instant {
    if index == 0 {
        return now;
    }
    let elapsed = if sync == DisplaySync::Vsync {
        now.saturating_duration_since(arrival).min(period / 2)
    } else {
        Duration::ZERO
    };
    now + period * index - elapsed
}

/// Move only deadlines inside the latch margin. Both images use the same
/// bounded advance and the one-frame queue preserves their order.
fn fixed_release(grid: RefreshGrid, due: Instant, lead: Duration) -> Instant {
    if due <= grid.anchor {
        return due;
    }
    let vblank = grid.time(grid.next(due));
    due.min(vblank - lead.min(grid.period / 4))
}

fn generation_period(target_fps: f64) -> Duration {
    Duration::from_secs_f64(1.0 / target_fps.max(30.0))
}

fn late_file_midpoint(now: Instant, due: Instant, tick: Duration, cost: Duration, lead: Duration) -> bool {
    now + tick * 3 / 2 > due && now + cost + lead > due + tick
}

fn continuous_capture_clock(live: bool, previous: Option<VideoFormat>, next: VideoFormat) -> bool {
    live && previous
        .is_some_and(|old| VideoFormat { transfer: next.transfer, full_range: next.full_range, ..old } == next)
}

// XeSS needs one field per original pair at every multiplier. Bound retries
// for a busy previous field by the next original, leaving room for Present.
fn xess_flow_deadline(arrival: Instant, source_period: Duration, lead: Duration) -> Instant {
    arrival + source_period - lead.min(source_period / 2)
}

// When capture and display run at the same fixed rate, a pair one capture
// tick apart has no refresh left for an interpolation. A rolling median of
// two ticks otherwise lets that interpolation displace a real frame.
fn vsync_pair_ticks(delta: Duration, capture: Duration, refresh: f64) -> Option<u32> {
    if (capture.as_secs_f64() * refresh - 1.0).abs() > 0.02 {
        return None;
    }
    (1..=2).find(|&ticks| delta.abs_diff(capture * ticks) <= capture / 4)
}

// In a two / three tick cadence, Balanced 2x has just one generated image
// per gap. Place it on the last available tick before the next original.
fn balanced_fraction(index: u32, actual: u32, ticks: Option<u32>) -> f32 {
    if ticks == Some(3) && actual == 2 { 2.0 / 3.0 } else { index as f32 / actual as f32 }
}

// Start generation immediately, then pace both submissions from the same
// capture timestamp. Drain the offset gradually on a switch to native rate.
fn balanced_vsync_due(
    previous: Option<Instant>,
    arrival: Instant,
    tick: Duration,
    phase: Duration,
    ticks: Option<u32>,
    actual: u32,
) -> Option<Instant> {
    let limit = arrival + tick + phase;
    match (ticks, actual) {
        (Some(2 | 3), 2) => Some(limit),
        (Some(1), 2) => Some((previous? + tick - tick / 8).min(limit)).filter(|&due| due > arrival),
        _ => None,
    }
}

// Work on a stack copy so the next sample still evicts the oldest one.
// Only the requested rank matters for the generation budget.
fn duration_percentile<const CAPACITY: usize>(window: &VecDeque<Duration>, percentile: usize) -> Duration {
    let mut scratch = [Duration::ZERO; CAPACITY];
    let values = &mut scratch[..window.len()];
    for (dest, sample) in values.iter_mut().zip(window) {
        *dest = *sample;
    }
    let rank = (values.len() * percentile).div_ceil(100) - 1;
    *values.select_nth_unstable(rank).1
}

const READY_SAMPLES: usize = 32;
const BUDGET_SAMPLES: usize = 16;

// Track the capture timeline in host time. A late USB/PCIe callback should not
// move both presentation deadlines by its whole delivery delay.
#[derive(Default)]
struct LivePairClock {
    last: Option<(Duration, Instant)>,
    ready: VecDeque<Duration>,
    phase: Option<Duration>,
    display_credit: Duration,
    burst: BurstBudget,
    pacer: ScanoutPacer,
    fractional: fractional::Clock,
    last_pair_grid: Option<RefreshGrid>,
}

impl LivePairClock {
    // A missing DXGI receipt can reset the statistics clock. Keep only
    // the last measured phase for scheduling, never for display statistics.
    // At two refreshes per output, 12 refreshes cover three source pairs.
    fn recent_pair_grid(&mut self, now: Instant, measured: Option<RefreshGrid>) -> Option<RefreshGrid> {
        self.last_pair_grid = measured.or_else(|| {
            self.last_pair_grid.filter(|grid| now.saturating_duration_since(grid.anchor) <= grid.period * 12)
        });
        self.last_pair_grid
    }

    // At 30 × 4 on 120 Hz, keep a full four refreshes between originals
    // even if the next callback beats the previous original's DXGI permit.
    // Center each deadline half a tick after its nominal slot. output_due
    // lets a ready image take its permit up to one tick before that deadline.
    fn quad_deadlines(&mut self, clock: OutputTime, period: Duration) -> [Instant; 4] {
        let anchor = self.transport_anchor(clock.pts, clock.arrival, period);
        std::array::from_fn(|i| anchor + period / 8 + period * (i as u32 + 1) / 4)
    }

    // Capture drivers may stamp callbacks instead of HDMI clock edges. Use the
    // transport period for adjacent pairs and steer it slowly towards arrival
    // time. This follows 59.94 on devices reporting 60 without tracking every
    // scheduling delay. A continuous cut can skip one clock update.
    fn transport_anchor(&mut self, pts: Duration, arrival: Instant, period: Duration) -> Instant {
        let predicted = self.last.and_then(|(last_pts, last)| {
            let gap = pts.checked_sub(last_pts)?;
            let pairs = if gap.abs_diff(period) <= period / 4 {
                1
            } else if gap.abs_diff(period * 2) <= period / 4 {
                2
            } else {
                return None;
            };
            Some(last + period * pairs)
        });
        self.correct_anchor(pts, arrival, predicted, period / 2, |error| (error / 24).min(period / 128))
    }

    fn anchor(&mut self, pts: Duration, arrival: Instant, tick: Duration) -> Instant {
        let predicted = self.last.and_then(|(prev_pts, prev)| {
            let delta = pts.checked_sub(prev_pts)?;
            (!delta.is_zero() && delta <= tick * 4).then(|| prev + delta)
        });
        self.correct_anchor(pts, arrival, predicted, tick, |error| error / 8)
    }

    fn correct_anchor(
        &mut self,
        pts: Duration,
        arrival: Instant,
        predicted: Option<Instant>,
        tolerance: Duration,
        correction: impl FnOnce(Duration) -> Duration,
    ) -> Instant {
        let anchor = predicted.map_or(arrival, |at| {
            let error = at.max(arrival) - at.min(arrival);
            if error >= tolerance {
                return arrival;
            }
            let step = correction(error);
            if arrival < at { at - step } else { at + step }
        });
        self.last = Some((pts, anchor));
        anchor
    }

    fn observe(&mut self, elapsed: Duration) {
        if self.ready.len() == READY_SAMPLES {
            self.ready.pop_front();
        }
        self.ready.push_back(elapsed);
    }

    fn display_credit(&mut self, measured: Option<Duration>, tick: Duration) -> Duration {
        // Under desktop composition the preceding flip can spend multiple ticks
        // in DXGI. Reclaim part of that wait gradually without moving a whole slot.
        let target = measured.unwrap_or_default().saturating_sub(tick / 2).min(tick);
        let step = tick / 32;
        self.display_credit = target.clamp(self.display_credit.saturating_sub(step), self.display_credit + step);
        self.display_credit
    }

    // A fast midpoint may catch an earlier refresh when the compositor
    // already queues the pair. Spend only measured queue time, leaving
    // space for recent GPU work and the current blit/latch margin.
    fn sampled_grid_credit(&self, refresh: Duration, lead: Duration) -> Duration {
        let Some(phase) = self.phase else { return Duration::ZERO };
        let work = phase.max(self.ready.back().copied().unwrap_or_default());
        self.display_credit.min(refresh.saturating_sub(work + lead))
    }

    fn readiness(&self) -> Option<Duration> {
        if self.ready.len() < 8 {
            return None;
        }
        Some(duration_percentile::<READY_SAMPLES>(&self.ready, 90))
    }

    fn grid_phase(
        &mut self,
        interval: Duration,
        refresh: Duration,
        margins: adapt::Margins,
        occupied: Duration,
    ) -> Duration {
        let initial = interval * 5 / 4;
        let Some(estimate) = self.readiness() else { return initial };
        // Reserve at most one extra refresh for a job crossing the next
        // capture. Leave room for the original before the two-pair limit.
        let extra = refresh.saturating_sub(margins.lead.max(refresh / 4));
        let cap = (interval * 2 + extra).saturating_sub(occupied.min(interval));
        let prior = self.phase.unwrap_or(initial).min(cap);
        // A step change in compute cost can consume an entire refresh.
        // Absorb it quickly and only recover unused time gradually.
        let recent = self.ready.back().copied().unwrap_or_default();
        let ready = if recent > prior + refresh / 2 { recent.max(estimate) } else { estimate };
        // Once generation overlaps the next capture, a 4K upload competes
        // with the blit. Reserve its latch margin within the same hard cap.
        let margin = if ready >= interval * 2 { margins.lead } else { margins.retry };
        let phase = (ready + margin).min(cap).clamp(prior.saturating_sub(interval / 32), prior + refresh * 2);
        self.phase = Some(phase);
        phase
    }

    fn phase(&mut self, tick: Duration, budget: Duration, margins: adapt::Margins, occupied: Duration) -> Duration {
        // For 60 -> 120 Hz the output tick is only 8.3 ms. Back up the
        // first original's deadline by a full tick while the inference path
        // warms up. Ready pairs may still submit at the first DXGI permit.
        let reserve = margins.lead.min(tick / 2) + occupied.min(tick / 2);
        let cap = budget.saturating_sub(reserve).max(tick / 2);
        let initial = if budget >= tick * 2 { tick * 3 / 2 } else { tick * 5 / 8 };
        let Some(estimate) = self.readiness() else { return initial.min(cap) };
        let target = (estimate + margins.retry).min(cap);
        let prior = self.phase.unwrap_or(initial).min(cap);
        let step = tick / 32;
        let phase = target.clamp(prior.saturating_sub(step), prior + step);
        self.phase = Some(phase);
        phase
    }
}

#[derive(Clone, Copy)]
struct LockedSlot {
    index: u32,
    cutoff: Duration,
    vblank: Instant,
    lead: Duration,
}

impl LockedSlot {
    fn release(self) -> Instant {
        self.vblank - self.lead
    }
    fn cutoff(self) -> Instant {
        self.vblank - (self.lead / 2).max(self.cutoff.min(self.lead))
    }
}

struct LockedPair {
    interpolation: Option<(LockedSlot, LockedSlot)>,
}

impl LockedPair {
    #[cfg(test)]
    fn new(
        grid: RefreshGrid,
        now: Instant,
        output_period: Duration,
        generation: Duration,
        last: Option<u32>,
        original_limit: Instant,
    ) -> Option<Self> {
        Self::measured(
            grid,
            now,
            output_period,
            generation,
            last,
            original_limit,
            adapt::Margins { lead: grid.period / 3, post: Duration::ZERO, cutoff: LOCK_CUTOFF_LEAD, retry: BUSY_RETRY },
        )
    }

    fn measured(
        grid: RefreshGrid,
        now: Instant,
        output_period: Duration,
        generation: Duration,
        last: Option<u32>,
        original_limit: Instant,
        margins: adapt::Margins,
    ) -> Option<Self> {
        let ratio = output_period.as_secs_f64() / grid.period.as_secs_f64();
        let stride = ratio.round() as u32;
        if !(1..=2).contains(&stride) || (ratio - f64::from(stride)).abs() > 0.04 {
            return None;
        }

        // Leave time for the display queue to latch the flip, including composition.
        let lead = margins.lead.clamp(grid.period / 5, grid.period / 3);
        // Offsets relative to the measured refresh count keep the slot order through wraparound.
        let next = |at| grid.next(at).wrapping_sub(grid.index) as i32;
        let slot = |offset| {
            let index = grid.index.wrapping_add_signed(offset);
            LockedSlot { index, vblank: grid.time(index), lead, cutoff: margins.cutoff }
        };
        let last = last.map_or(-2, |index| index.wrapping_sub(grid.index) as i32);
        let first = next(now + lead).max(last + 1);
        if first > 5 {
            return None;
        }
        let generated = next(now + lead + generation + margins.retry).max(last + stride as i32);
        let interpolation = (generated <= first + stride as i32)
            .then(|| (slot(generated), slot(generated + stride as i32)))
            .filter(|(_, original)| original.release() <= original_limit);
        Some(Self { interpolation })
    }
}

#[derive(Default)]
enum LockRecovery {
    #[default]
    Available,
    RetryAt(Instant),
    AwaitDisplayChange,
}

impl LockRecovery {
    fn can_try(&self, now: Instant) -> bool {
        match self {
            Self::Available => true,
            Self::RetryAt(retry) => now >= *retry,
            Self::AwaitDisplayChange => false,
        }
    }
}

#[derive(Clone, Copy)]
struct CompetitiveWindow {
    deadline: Instant,
    original_after: Instant,
}

#[derive(Clone, Copy)]
struct ScanoutHold {
    until: Instant,
    present_id: u32,
    submitted_qpc: u64,
    original: Option<u64>,
}

impl ScanoutHold {
    fn applies(self, slot: &Slot) -> bool {
        self.original.is_none_or(|id| slot.previous.is_none() && slot.reference.sequence == id)
    }

    fn confirmed(self, sample: ScanoutSample) -> bool {
        self.present_id != 0
            && sample.present_id != 0
            && sample.sync_qpc >= self.submitted_qpc
            && sample.present_id == self.present_id
    }
}

impl CompetitiveWindow {
    fn imminent(self, now: Instant, capture_period: Duration) -> bool {
        now < self.deadline && self.deadline - now <= capture_period / 2
    }

    #[cfg(test)]
    fn new(now: Instant, output_interval: Duration, refresh: Option<Instant>, generation_budget: Duration) -> Self {
        Self::measured(now, output_interval, refresh, generation_budget, PRESENT_LEAD, AFTER_VBLANK)
    }

    fn measured(
        now: Instant,
        output_interval: Duration,
        refresh: Option<Instant>,
        generation_budget: Duration,
        lead: Duration,
        post: Duration,
    ) -> Self {
        let original_after = now + output_interval;
        if let Some(refresh) =
            refresh.filter(|refresh| *refresh <= original_after && *refresh >= now + lead + generation_budget)
        {
            return Self { deadline: refresh - lead, original_after: (refresh + post).min(original_after) };
        }
        // Reserve enough time to submit the original when generation runs out of budget.
        let deadline = original_after - lead.min(output_interval / 2);
        Self { deadline, original_after }
    }
}

#[derive(Default)]
struct CompetitiveBudget {
    recent: VecDeque<Duration>,
    missed_pair: bool,
}

impl CompetitiveBudget {
    fn estimated(&self) -> Duration {
        if self.recent.len() < 5 {
            return Duration::from_millis(1);
        }
        duration_percentile::<BUDGET_SAMPLES>(&self.recent, 80)
    }

    fn complete(&mut self, cost: Duration) -> bool {
        if self.recent.len() == BUDGET_SAMPLES {
            self.recent.pop_front();
        }
        self.recent.push_back(cost);
        std::mem::take(&mut self.missed_pair)
    }

    fn missed(&mut self) {
        self.missed_pair = true;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct VfgModel {
    hdr: bool,
    size: [u32; 2],
    quality: u32,
}

// Both backends produce ordinary textures, so the same deadlines, queue
// limits, display feedback and audio clock apply. XeSS owns a proxy swap chain.
enum PairGenerator {
    Vfg(Box<Vfg>),
    Memc(Memc),
}

impl PairGenerator {
    fn backend(&self) -> Backend {
        match self {
            Self::Vfg(_) => Backend::Vfg,
            Self::Memc(_) => Backend::Memc,
        }
    }

    fn as_vfg(&self) -> Option<&Vfg> {
        match self {
            Self::Vfg(vfg) => Some(vfg),
            Self::Memc(_) => None,
        }
    }

    fn indexed(&self) -> bool {
        self.as_vfg().is_some_and(Vfg::indexed)
    }

    fn ready_event(&self) -> Option<HANDLE> {
        match self {
            Self::Vfg(v) => v.ready_event(),
            Self::Memc(m) => m.ready_event(),
        }
    }

    fn discard(&self) {
        match self {
            Self::Vfg(v) => v.discard(),
            Self::Memc(m) => m.discard(),
        }
    }

    fn reset_history(&self) {
        match self {
            Self::Vfg(v) => v.reset_history(),
            Self::Memc(m) => m.reset_history(),
        }
    }

    fn collect(&self) -> Result<Option<(Texture, f64)>, String> {
        match self {
            Self::Vfg(v) => v.collect(),
            Self::Memc(m) => m.collect(),
        }
    }
}

// Driver queries can stall for more than a refresh. The probe receives a
// monitor handle and an epoch so a late reply cannot cross a mode switch.
struct DisplayProbe {
    requests: std::sync::mpsc::SyncSender<(usize, u64)>,
    samples: std::sync::mpsc::Receiver<(usize, u64, Option<crate::gpu::VrrStatus>)>,
    epoch: u64,
}

impl DisplayProbe {
    fn new(monitor: usize) -> Self {
        let (requests, monitors) = std::sync::mpsc::sync_channel(1);
        let (results, samples) = std::sync::mpsc::channel();
        // Closing the request channel ends the worker. Never block the render
        // thread on a driver call during shutdown.
        let _ = thread::Builder::new().name("display-status".into()).spawn(move || {
            for (monitor, epoch) in monitors {
                if results.send((monitor, epoch, Gpu::vrr_status(monitor))).is_err() {
                    break;
                }
            }
        });
        let probe = Self { requests, samples, epoch: 0 };
        probe.request(monitor);
        probe
    }

    fn invalidate(&mut self) {
        self.epoch += 1;
    }

    fn request(&self, monitor: usize) {
        let _ = self.requests.try_send((monitor, self.epoch));
    }

    fn poll(&self, monitor: usize) -> Option<crate::gpu::VrrStatus> {
        let status = self
            .samples
            .try_iter()
            .filter(|&(id, epoch, _)| id == monitor && epoch == self.epoch)
            .last()
            .and_then(|(_, _, status)| status);
        self.request(monitor);
        status
    }
}

struct Engine {
    gpu: Gpu,
    pair: Option<PairGenerator>,
    xess: Option<Xess>,
    xess_active: bool,
    xess_next_id: u32,
    last_xess: Option<Rc<RealFrame>>,
    load: Option<(VfgModel, VfgLoad)>,
    index_wanted: bool,
    attempted: bool,
    requested: Settings,
    settings: Settings,
    format: Option<VideoFormat>,
    last_sample: Option<CaptureFrame>,
    last_input_pts: Option<Duration>,
    // Source time of a switch between enabled white balance algorithms.
    balance_switch: Option<Duration>,
    fixed_rate: FixedRate,
    redraw_pending: bool,
    upload_path: adapt::UploadPath,
    // Only the latest original is needed to form the next pair. Queued slots
    // keep their own references until they are displayed or cancelled.
    latest_frame: Option<Rc<RealFrame>>,
    slots: VecDeque<Slot>,
    last_real: Option<u64>,
    cadence: Cadence,
    pair_clock: LivePairClock,
    preview: preview::Clock,
    native_pacing: bool,
    driver_refresh: pacing::DriverRefresh,
    allow_four_refresh: bool,
    four_confirmed: bool,
    quarter_feedback: adapt::QuarterFeedback,
    pace_vrr: bool,
    real_due: Option<Instant>,
    metrics: Metrics,
    refresh: f64,
    frequency: u64,
    monitor: usize,
    last_locked_refresh: Option<u32>,
    lock_miss_streak: u8,
    lock_has_confirmed: bool,
    lock_recovery: LockRecovery,
    scanout_hold: Option<ScanoutHold>,
    present_blocked: bool,
    competitive_budget: CompetitiveBudget,
    last_generated_source: Option<u64>,
    consecutive_generated_sources: u8,
    process_start: Instant,
    capture_last_seen: Instant,
    replaced: u64,
    audio_sync: Option<Arc<AvSync>>,
    video_delay: VideoDelay,
    display_cost: adapt::DisplayCost,
    file_timing: adapt::FileTiming,
    p010: adapt::P010Path,
    noise: NoiseProfile,
    video_init_error: String,
    hdr_output_error: String,
    hdr_retry: Option<Instant>,
    video_ready: u32,
    simulated: bool,
    live_source: bool,
}

impl Engine {
    fn new(
        gpu: Gpu,
        settings: Settings,
        process_start: Instant,
        audio_sync: Option<Arc<AvSync>>,
        simulated: bool,
        live_source: bool,
    ) -> Self {
        let refresh = gpu.refresh();
        let monitor = gpu.monitor();
        let mut metrics = Metrics::new();
        metrics.value.monitor_hz = refresh;
        if refresh.is_none() {
            metrics.value.fallbacks.note(Reason::Clock);
        }
        Self {
            gpu,
            pair: None,
            xess: None,
            xess_active: false,
            xess_next_id: 1,
            last_xess: None,
            load: None,
            index_wanted: false,
            attempted: false,
            requested: settings,
            settings,
            format: None,
            last_sample: None,
            last_input_pts: None,
            balance_switch: None,
            fixed_rate: FixedRate::default(),
            redraw_pending: false,
            upload_path: adapt::UploadPath::default(),
            latest_frame: None,
            slots: VecDeque::new(),
            last_real: None,
            cadence: Cadence::new(),
            pair_clock: LivePairClock::default(),
            preview: preview::Clock::default(),
            native_pacing: !std::env::var_os("HALCYON_NATIVE_PACING").is_some_and(|v| v == "0"),
            pace_vrr: false,
            real_due: None,
            driver_refresh: pacing::DriverRefresh::default(),
            allow_four_refresh: !std::env::var_os("HALCYON_VFG_FOUR_REFRESH").is_some_and(|v| v == "0"),
            four_confirmed: false,
            quarter_feedback: Default::default(),
            metrics,
            refresh: refresh.unwrap_or(60.0),
            process_start,
            capture_last_seen: Instant::now(),
            replaced: 0,
            frequency: qpc_frequency(),
            monitor,
            last_locked_refresh: None,
            lock_miss_streak: 0,
            lock_has_confirmed: false,
            lock_recovery: LockRecovery::Available,
            scanout_hold: None,
            present_blocked: false,
            competitive_budget: CompetitiveBudget::default(),
            last_generated_source: None,
            consecutive_generated_sources: 0,
            audio_sync,
            video_delay: VideoDelay::default(),
            display_cost: Default::default(),
            file_timing: Default::default(),
            p010: Default::default(),
            noise: Default::default(),
            video_init_error: String::new(),
            hdr_output_error: String::new(),
            hdr_retry: None,
            video_ready: 0,
            simulated,
            live_source,
        }
    }

    fn run(&mut self, commands: &Mutex<Updates>, feed: &Feed, output: &Mutex<Snapshot>) -> Result<(), String> {
        let mut updated = Instant::now();
        let mut previous_signal = Signal::Waiting;
        let mut capture_power = crate::power::PlaybackPower::default();
        let timer = DeadlineTimer::new();
        if timer.0.is_none() {
            self.metrics.value.fallbacks.note(Reason::Timer);
        }
        if feed.event().is_none() {
            self.metrics.value.fallbacks.note(Reason::Wake);
        }
        let mut view_size = None;
        let mut source_to_redraw = None;
        let mut probe = DisplayProbe::new(self.monitor);
        self.configure_reflex();
        // Wait for the first negotiated signal before initializing SDR-only effects.
        feed.set_dedup(self.settings.dedup);
        loop {
            let (settings, settings_due, size, display_changed, recording) = {
                let mut commands = commands.lock().unwrap();
                if commands.stop {
                    return Ok(());
                }
                let (settings, due) = commands.take_settings(self.requested, Instant::now());
                if let Some(visible) = commands.dashboard.take() {
                    self.metrics.set_dashboard(visible);
                }
                (
                    settings,
                    due,
                    commands.size.take(),
                    std::mem::take(&mut commands.display_changed),
                    commands.recording.take(),
                )
            };
            if let Some(request) = recording {
                if self.xess.is_some() {
                    self.reset_timing();
                    self.unload_backend();
                    self.configure_flow();
                }
                crate::recording::attach(&self.gpu, request);
                self.redraw_pending = true;
            }
            if let Some(settings) = settings {
                self.apply_settings(feed, settings, &mut source_to_redraw)?;
            }
            if display_changed {
                probe.invalidate();
                // A mode switch on the same HMONITOR need not resize the client.
                self.refresh_monitor();
                self.gpu.reset_scanout();
                self.reset_lock_feedback();
                self.reset_display_timing();
                self.hdr_output_error.clear();
                self.hdr_retry = None;
                self.refresh_video();
                self.redraw_pending = true;
            }
            if let Some(Viewport { width, height, fullscreen }) = size
                && size != view_size
            {
                // Never consume an in-flight VRR query from the previous flip path.
                if view_size.is_some_and(|old: Viewport| old.fullscreen != fullscreen) {
                    probe.invalidate();
                    probe.request(self.monitor);
                }
                self.resize(width, height, fullscreen)?;
                view_size = size;
            }
            let capture_period = self.format.map_or(Duration::from_micros(16_667), |format| format.rate.period());
            // A full 4K duplicate check can span the end of the generation
            // window. Service the GPU / VSync wake first. Near a generation
            // deadline, leave new input in the mailbox until the pending
            // image is ready or the job expires.
            if self.paced_pairs() && !self.slots.is_empty() {
                // The upload guard can continue without taking input. Consume
                // a new receipt before releasing the next grid-paced image.
                if self.metrics.pending_scanout() && self.slots.front().and_then(Slot::paced_tick).is_some() {
                    self.poll_scanout();
                }
                self.output(Instant::now())?;
                if let Some(deadline) = self.input_guard_deadline(Instant::now(), capture_period) {
                    self.wait_for_work(feed, &timer, deadline);
                    continue;
                }
            }
            let (sample, reflex, source) = self.take_input(feed, capture_period);
            if let Some(elapsed) = reflex.as_ref().and_then(|input| input.slept) {
                self.metrics.reflex_slept(elapsed);
            }
            self.collect_gpu_timings(capture_period);
            self.metrics.value.captured = sample.captured;
            self.metrics.value.skipped += sample.replaced.saturating_sub(self.replaced);
            self.replaced = sample.replaced;
            self.metrics.value.capture_replaced = sample.replaced;
            self.metrics.value.detail = sample.detail;
            self.poll_scanout();
            if sample.discontinuity {
                source_to_redraw = None;
                self.restart_timeline();
            }
            // Give a playing file its next original for the transition. If
            // paused, apply the final result in the single retained redraw.
            let redraw_due = source_to_redraw.as_ref().map(|frame: &CaptureFrame| {
                if self.balance_switch.is_some() && frame.file_release.is_some() {
                    frame.arrival + capture_period * 2
                } else {
                    frame.arrival
                }
            });
            if let Some(frame) = sample.frame {
                // A decoder sample can arrive during a settings change. If the
                // GPU is still busy, retry the newest sample on the paused file.
                if source_to_redraw.is_some() {
                    source_to_redraw = Some(frame.clone());
                }
                self.capture_last_seen = frame.arrival;
                self.accept(frame, reflex.filter(|_| !sample.discontinuity), source)?;
                if self.last_sample.is_some() {
                    source_to_redraw = None;
                }
            } else if redraw_due.is_some_and(|due| Instant::now() >= due)
                && let Some(mut frame) = source_to_redraw.clone()
            {
                frame.arrival = Instant::now();
                frame.copy_time = Duration::ZERO;
                frame.file_release = None;
                self.accept(frame, None, InputSample::Redraw)?;
                if self.last_sample.is_some() {
                    source_to_redraw = None;
                }
            }
            let now = Instant::now();
            let signal = if !feed.file
                && sample.signal == Signal::Live
                && now - self.capture_last_seen > Duration::from_millis(500)
            {
                Signal::Lost
            } else {
                sample.signal
            };
            if !feed.file {
                capture_power.set_playing(signal == Signal::Live);
            }
            if signal != previous_signal && signal != Signal::Live {
                self.restart_timeline();
            }
            previous_signal = signal;
            self.metrics.value.signal = signal;
            self.load_backend();
            if self.redraw_pending {
                self.redraw_current();
            }
            let now = Instant::now();
            let queued = self.slots.len();
            self.output(now)?;
            if updated.elapsed() >= SNAPSHOT_INTERVAL {
                self.refresh_status(now, &probe);
                *output.lock().unwrap() = self.metrics.live_snapshot();
                updated = now;
            }
            let next_snapshot = updated + SNAPSHOT_INTERVAL;
            let wake = settings_due.map_or(next_snapshot, |due| due.min(next_snapshot));
            let wake = if source_to_redraw.is_some() {
                let retry = Instant::now() + self.margins().retry;
                wake.min(redraw_due.unwrap_or(retry).max(retry))
            } else {
                wake
            };
            if self.redraw_pending {
                continue;
            }
            if self.slots.len() < queued
                && self.pair.is_some()
                && self.generation_index().is_some_and(|index| !self.slots[index].submitted)
            {
                continue;
            }
            self.wait_for_work(feed, &timer, wake);
        }
    }

    fn refresh_status(&mut self, now: Instant, probe: &DisplayProbe) {
        self.refresh_video();
        let status = probe.poll(self.monitor);
        if let Some(driver) = status {
            self.metrics.value.vrr_samples += 1;
            self.metrics.value.vrr_active_samples += u64::from(driver.active);
        }
        self.metrics.value.driver_vrr = status;
        let stable = self.metrics.fixed_grid(now).is_some();
        let prior_clock = self.driver_clock();
        self.driver_refresh.observe(status.map(|s| s.active), stable);
        if prior_clock != self.driver_clock() {
            // Never carry a fixed-grid correction onto the content clock.
            // Retain readiness history and frames already in flight.
            self.pair_clock.display_credit = Duration::ZERO;
            self.pair_clock.last_pair_grid = None;
            self.reset_display_feedback();
        }
        if let Some(trace) = &self.metrics.trace
            && let Some(driver) = status
        {
            // Only record whether this process is in front. A background
            // fullscreen trace is not evidence of foreground VRR behaviour.
            use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
            let mut owner = 0;
            unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut owner)) };
            trace.record(
                "foreground",
                qpc_now(),
                self.metrics.value.vrr_samples,
                None,
                u64::from(owner == std::process::id()),
            );
            trace.record(
                "vrr_sample",
                qpc_now(),
                self.metrics.value.vrr_samples,
                Some(u64::from(driver.active)),
                u64::from(self.driver_refresh.variable),
            );
        }
        self.metrics.value.adapter_id = self.gpu.adapter_id();
        let (caps, pool) = self.gpu.pool();
        self.metrics.value.pool = pool;
        self.metrics.value.spatial_video.nis_threads = caps >> 8;
        self.metrics.value.output_size = self.gpu.output_size();
        self.metrics.value.excess_present_credits = self.gpu.excess_present_credits();
        self.metrics.value.active_backend =
            if self.xess_active { Some(Backend::Xess) } else { self.pair.as_ref().map(PairGenerator::backend) };
        let vfg = self.pair.as_ref().and_then(PairGenerator::as_vfg);
        self.metrics.value.vfg_indexed = vfg.is_some_and(Vfg::indexed);
        self.metrics.value.vfg_inference_size = vfg.map(|vfg| vfg.size);
        if let Some(error) = vfg.and_then(Vfg::index_error) {
            self.metrics.value.vfg_index_error = error;
        }
        self.collect_backend_status();
    }

    fn collect_backend_status(&mut self) {
        let stats = &mut self.metrics.value;
        stats.applied_settings = Some(self.settings);
        stats.reflex.details = self.gpu.reflex_report();
        (stats.flow_active, stats.flow_usage) = self.gpu.flow_usage();
        self.gpu.collect_fallbacks(&mut stats.fallbacks);
        stats.collect_fallbacks();
    }

    fn restart_timeline(&mut self) {
        self.metrics.value.playback_epoch += 1;
        self.reset_timing();
        if let Some(sync) = &self.audio_sync {
            self.video_delay.lost(sync);
        }
    }

    fn apply_settings(
        &mut self,
        feed: &Feed,
        mut settings: Settings,
        source_to_redraw: &mut Option<CaptureFrame>,
    ) -> Result<(), String> {
        if let Some(fallback) = self.metrics.value.nr_fallback {
            let edition = settings.nr_edition;
            fallback.apply(&mut settings, edition);
        }
        let retained = feed.file.then(|| self.last_sample.clone()).flatten();
        if !feed.file && self.settings.white_balance != settings.white_balance {
            self.gpu.prepare_capture_balance(settings.white_balance)?;
        }
        if self.settings.hud != settings.hud || self.settings.active_backend() != settings.active_backend() {
            prepare_hud(&self.gpu, settings)?;
        }
        self.requested = settings;
        feed.set_dedup(settings.dedup);
        feed.set_file_history(settings);
        self.configure(settings.for_signal(self.native_hdr()));
        // Source-side changes invalidate the GPU image. A paused file
        // has no next decoder sample, so keep its input until upload succeeds.
        if retained.is_some() && self.last_sample.is_none() {
            *source_to_redraw = retained;
        }
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32, fullscreen: bool) -> Result<(), String> {
        self.metrics.value.fullscreen = fullscreen;
        self.metrics.value.composition = None;
        if let Some(trace) = &self.metrics.trace {
            let stage = if fullscreen { "viewport_fullscreen" } else { "viewport_windowed" };
            trace.record(stage, qpc_now(), width.into(), None, height.into());
        }
        if let Err(error) = self.gpu.resize(width, height) {
            if !self.gpu.output_hdr() {
                return Err(error);
            }
            self.hdr_output_error = error;
            self.refresh_video();
            self.gpu.resize(width, height)?;
        }
        // A borderless transition can change the flip path even when
        // the client dimensions and physical monitor stay the same.
        for slot in &mut self.slots {
            slot.prepared = None;
        }
        self.pair_clock.display_credit = Duration::ZERO;
        self.gpu.reset_scanout();
        self.refresh_monitor();
        if !self.xess_active {
            self.reset_lock_feedback();
            self.reset_display_timing();
            self.redraw_pending = true;
        }
        Ok(())
    }

    // A 4K upload can straddle a flip or an in-flight midpoint. Defer
    // input only while the front slot is close enough to its deadline.
    fn input_guard_deadline(&self, now: Instant, capture_period: Duration) -> Option<Instant> {
        let slot = self.slots.front()?;
        let tick = slot.paced_tick().unwrap_or_else(|| Duration::from_secs_f64(1.0 / self.refresh.max(1.0)));
        let pending_margin = self.pair_clock.burst.pending_margin(tick).min(capture_period / 3);
        let margin = if slot.prepared.is_some() {
            (slot.sync_interval > 1 || slot.source_paced)
                .then(|| self.pair_clock.burst.upload_margin(tick).min(capture_period / 3))
        } else {
            let ready = slot.submitted || slot.generated.is_some() || slot.previous.is_none();
            (ready && !self.present_blocked).then_some(pending_margin)
        };
        if let Some(margin) = margin {
            let due = self.output_due(slot);
            if now < due && due - now <= margin {
                return Some(due);
            }
        }
        if !slot.submitted {
            return None;
        }
        if let Some(window) = slot.competitive.filter(|w| w.imminent(now, capture_period)) {
            return Some(window.deadline);
        }

        // The midpoint and its original share an upload budget.
        let next = self.slots.get(1)?;
        let same_pair = slot.refresh_paced
            && slot.previous.is_some()
            && next.previous.is_none()
            && Rc::ptr_eq(&slot.reference, &next.reference);
        (same_pair && now < next.due && next.due - now <= pending_margin).then_some(next.due)
    }

    fn collect_gpu_timings(&mut self, capture_period: Duration) {
        for timing in self.gpu.upload_times(self.metrics.trace.is_some()) {
            self.record_upload(timing, capture_period);
        }
        if self.live_source
            && !self.settings.generation_enabled
            && self.native_pacing
            && let Some(trace) = &self.metrics.trace
        {
            for [id, qpc] in self.gpu.preview_times() {
                trace.record("native_blit_done", qpc, id, None, 0);
            }
        }
        for times in self.gpu.video_times() {
            self.metrics.enhancement(times);
            for (stage, ms) in [Stage::VideoVsr, Stage::VideoHdr, Stage::VideoSpatial].into_iter().zip(times) {
                if ms >= 0.0 {
                    self.metrics.add(stage, Duration::from_secs_f64(ms / 1000.0));
                }
            }
        }
        for [flow, nr] in self.gpu.source_times() {
            if flow >= 0.0 {
                let elapsed = Duration::from_secs_f64(flow / 1000.0);
                if !self.live_source && self.xess_active {
                    self.file_timing.flow(elapsed);
                }
                self.metrics.add(Stage::Flow, elapsed);
            }
            if nr >= 0.0 {
                self.metrics.add(Stage::NeuralRendering, Duration::from_secs_f64(nr / 1000.0));
            }
        }
    }

    fn record_upload(&mut self, timing: crate::gpu::UploadTiming, capture_period: Duration) {
        let elapsed = Duration::from_secs_f64(timing.millis / 1000.0);
        if !self.live_source {
            self.file_timing.uploaded(elapsed);
        }
        self.metrics.finish_upload(timing.sequence, timing.millis);
        self.metrics.add(Stage::Upload, elapsed);
        if self.settings.white_balance == WhiteBalance::Smart && timing.tint.iter().all(|v| v.is_finite()) {
            self.metrics.value.balance_tint = Some(timing.tint);
        }
        if timing.balance_analysis_ms >= 0.0 {
            self.metrics.add(Stage::BalanceAnalysis, Duration::from_secs_f64(timing.balance_analysis_ms / 1000.0));
        }

        // The native bridge reports -2 for decoder textures, -1 for staged
        // copies and a nonnegative copy duration for direct writes.
        if timing.direct_write_ms == -2.0 {
            self.metrics.value.decoded_textures += 1;
        } else {
            let cpu = Duration::from_secs_f64(timing.cpu_ms / 1000.0);
            let gpu = Duration::from_secs_f64((timing.millis - timing.cpu_ms).max(0.0) / 1000.0);
            let direct = timing.direct_write_ms >= 0.0;
            self.pair_clock.burst.gpu_upload(gpu);
            let low_latency = self.low_latency_preview();
            if low_latency {
                self.preview.upload(direct, gpu);
            } else if self.live_source && !self.settings.generation_enabled {
                self.preview.smooth_upload(gpu);
            }
            if let Some(trace) = &self.metrics.trace {
                trace.record(
                    "upload_cost_us",
                    qpc_now(),
                    timing.sequence,
                    Some(cpu.as_micros() as u64),
                    gpu.as_micros() as u64,
                );
            }
            if self.format.is_some_and(|f| f.pixel == crate::video::PixelFormat::P010) {
                self.p010.observe(direct, cpu + gpu);
                if !direct {
                    self.metrics.value.fallbacks.note(Reason::P010);
                }
            } else {
                let interval = generation_period(self.metrics.value.target_fps).min(capture_period);
                let available = interval.saturating_sub(self.margins().lead.min(interval / 2));
                if low_latency {
                    self.upload_path.observe_preview(direct, cpu, gpu, available, self.refresh_period());
                } else {
                    self.upload_path.observe(direct, cpu, gpu, available);
                }
                if self.upload_path.selected() {
                    self.metrics.value.fallbacks.note(Reason::SlowUpload);
                }
            }
            if direct {
                self.metrics.value.direct_uploads += 1;
            } else {
                self.metrics.value.staged_uploads += 1;
            }
        }
        if let Some(trace) = &self.metrics.trace
            && timing.completed_qpc != 0
        {
            trace.record("upload_gpu_done", timing.completed_qpc, timing.sequence, None, 0);
        }
    }

    fn present_mode(&self) -> DisplaySync {
        effective_sync(self.settings.display_sync, self.metrics.value.tearing_supported)
    }

    fn paced_pairs(&self) -> bool {
        self.live_source && self.pair.is_some() && (self.present_mode() == DisplaySync::Vsync || self.pace_vrr)
    }

    fn fixed_pairs(&self) -> bool {
        self.pair.is_some()
            && self.present_mode() != DisplaySync::Vrr
            && self.metrics.value.simulated_display_hz.is_none()
            && !self.metrics.value.driver_vrr.is_some_and(|driver| driver.active)
            && !self.driver_clock()
            && !self.metrics.value.display_lock.requested
    }

    // Prepare the next midpoint while the previous original waits for VSync.
    // Only the front slot can present. Both generators own one pending job.
    fn generation_index(&self) -> Option<usize> {
        if self.live_source && !self.paced_pairs() {
            self.slots.front().is_some_and(|slot| slot.previous.is_some()).then_some(0)
        } else {
            self.slots.iter().position(|slot| slot.previous.is_some() && slot.generated.is_none())
        }
    }

    fn dedup_mode(&self, format: VideoFormat) -> DedupMode {
        if self.live_source { self.settings.dedup.for_rate(format.rate) } else { DedupMode::Off }
    }

    fn refresh_period(&self) -> Duration {
        Duration::from_secs_f64(1.0 / self.refresh.max(24.0))
    }

    fn margins(&self) -> adapt::Margins {
        self.display_cost.margins(self.refresh_period())
    }

    fn file_at_refresh(&mut self) -> bool {
        let target = self.metrics.value.target_fps;
        !self.live_source
            && target > 0.
            && self.file_timing.at_capacity(
                Duration::from_secs_f64(1.0 / target),
                self.refresh_period(),
                self.margins().cutoff,
            )
    }
    fn wait_for_work(&mut self, feed: &Feed, timer: &DeadlineTimer, mut wake: Instant) {
        let retry_delay = self.margins().retry;
        let now = Instant::now();
        if !feed.file && self.metrics.value.signal == Signal::Live {
            wake = wake.min(self.capture_last_seen + Duration::from_millis(500));
        }
        let scanout = self.metrics.pending_scanout().then(|| self.gpu.scanout_event()).flatten();
        if self.load.is_some() || (self.xess.is_some() && !self.xess_active) {
            wake = wake.min(now + Duration::from_millis(4));
        }

        let mut generation = None;
        let mut display = None;
        if let Some(slot) = self.slots.front() {
            if let Some(target) = slot.locked {
                wake = wake.min(target.cutoff());
            }
            if let Some(window) = slot.competitive {
                wake = wake.min(window.deadline);
            }
            if let Some(generator) = &self.pair
                && let Some(index) = self.generation_index()
                && self.slots[index].generated.is_none()
            {
                let job = &self.slots[index];
                generation = generator.ready_event();
                // Preserve the timeout even if the fence never fires.
                if index == 0 && job.competitive.is_none() {
                    let expiry = self
                        .slots
                        .get(1)
                        .filter(|next| {
                            job.refresh_paced && next.previous.is_none() && Rc::ptr_eq(&job.reference, &next.reference)
                        })
                        .map_or_else(|| job.due + generation_period(self.metrics.value.target_fps), |next| next.due);
                    wake = wake.min(expiry);
                }
                if generation.is_none() && (job.submitted || job.can_start_generation(now)) {
                    wake = wake.min(now + retry_delay);
                }
            } else if !self.present_blocked
                && !slot.submitted
                && let Some(expires) = slot.flow_deadline
            {
                wake = wake.min(expires);
                generation = self.gpu.flow_event();
                if generation.is_none() {
                    wake = wake.min(now + retry_delay);
                }
            }
            if self.present_blocked {
                display = self.gpu.present_blocker();
                // A missed flip notification must not delay a 120 Hz pair
                // past the original's deadline.
                let retry = if slot.refresh_paced {
                    generation_period(self.metrics.value.target_fps) / 2
                } else {
                    Duration::from_secs_f64(0.5 / self.refresh.max(24.0))
                };
                wake = wake.min(now + retry);
            }
            // A pending receipt can extend the release of the next flip. Wake
            // at the normal release too, in case the auto-reset event raced
            // another completion. Poll again before granting extra time.
            if slot.waits_for_receipt(self.settings.selected_multiplier())
                && self.metrics.pending_scanout()
                && let Some(tick) = slot.paced_tick()
            {
                let release = slot.due - tick * 3 / 8;
                if now < release {
                    wake = wake.min(release);
                }
            }
            let due = self.output_due(slot);
            if due > now {
                wake = wake.min(due);
            } else if !self.present_blocked
                && (slot.grid_interval.is_some() || slot.source_paced || slot.preview.is_some())
                && (slot.previous.is_none() || slot.generated.is_some())
            {
                // Launching the next pair can cross a pre-blitted picture's
                // deadline. Its flip must not sleep on the next CUDA fence,
                // including a carried 3x/4x picture.
                return;
            } else if generation.is_none() && display.is_none() {
                wake = wake.min(now + retry_delay);
            }
        }
        let permitted = timer.wait(feed, wake.saturating_duration_since(Instant::now()), generation, display, scanout);
        if let Some(late) = Instant::now().checked_duration_since(wake) {
            self.display_cost.wake(late);
        }
        if permitted && let Some(handle) = display {
            self.gpu.present_ready(handle);
        }
    }

    fn refresh_monitor(&mut self) {
        self.metrics.value.monitor_hz = self.gpu.refresh();
        self.metrics.value.driver_vrr = None;
        self.driver_refresh = pacing::DriverRefresh::default();
        self.refresh = self.metrics.value.monitor_hz.unwrap_or(60.0);
        if self.metrics.value.monitor_hz.is_none() {
            self.metrics.value.fallbacks.note(Reason::Clock);
        }
    }

    fn poll_scanout(&mut self) {
        let monitor = self.gpu.monitor();
        if self.monitor != monitor {
            self.monitor = monitor;
            self.refresh_monitor();
            self.gpu.reset_scanout();
            self.reset_lock_feedback();
            self.reset_display_timing();
            self.metrics.lose_scanout_samples();
            return;
        }
        let batch = self.gpu.scanout();
        if batch.composition != -2 {
            let mode = (batch.composition >= 0).then_some(batch.composition);
            if self.metrics.value.composition != mode {
                self.reset_preview();
                self.metrics.value.composition = mode;
                if let Some(trace) = &self.metrics.trace {
                    trace.record(
                        "dxgi_composition",
                        qpc_now(),
                        self.metrics.value.displayed,
                        mode.map(|n| n as u64),
                        u64::from(self.metrics.value.fullscreen),
                    );
                }
            }
        }
        if batch.disjoint != 0 {
            self.metrics.value.scanout.discontinuities += 1;
            if !self.xess_active {
                self.reset_lock_feedback();
                self.reset_display_feedback();
            }
            self.metrics.lose_scanout_samples();
        }
        if batch.overrun != 0 {
            self.reset_preview();
            self.metrics.value.scanout.sample_overruns += u64::from(batch.overrun);
            self.metrics.lose_scanout_samples();
            self.fallback_display_lock(Instant::now());
        }
        if batch.max_gap_qpc != 0 && self.frequency != 0 {
            let ms = batch.max_gap_qpc as f64 * 1000.0 / self.frequency as f64;
            let max_gap = &mut self.metrics.value.scanout.max_poll_gap_ms;
            *max_gap = Some(max_gap.map_or(ms, |last| last.max(ms)));
        }
        let qpc = qpc_now();
        let now = Instant::now();
        for &sample in &batch.samples[..batch.count as usize] {
            if let Some(trace) = &self.metrics.trace {
                trace.record(
                    "dxgi_sample",
                    sample.sync_qpc,
                    u64::from(sample.present_id),
                    Some(u64::from(sample.present_refresh)),
                    u64::from(sample.sync_refresh),
                );
            }
            if let Some(hold) = self.scanout_hold
                && hold.confirmed(sample)
            {
                if now < hold.until && !self.slots.is_empty() {
                    self.metrics.value.scanout_releases += 1;
                }
                self.scanout_hold = None;
            }
            let misses = self.metrics.value.display_lock.missed;
            let confirmed = self.metrics.value.display_lock.confirmed;
            let last_count = self.metrics.value.displayed;
            let displayed = self.metrics.scanout(sample, now, qpc, self.frequency, self.refresh, self.xess_active);
            if displayed.is_some() && self.live_source && !self.settings.generation_enabled {
                self.preview.confirm(sample.present_id, sample.present_refresh);
            }
            if self.metrics.value.displayed != last_count
                && self.four_confirmed
                && self.settings.selected_multiplier() == 3
                && self.settings.dedup == DedupMode::HalfRate
            {
                self.quarter_feedback.receipt(sample.present_id, sample.present_refresh);
            }
            if self.metrics.value.displayed != last_count
                && let Some(shift) = self.pair_clock.pacer.confirm(
                    sample.present_id,
                    self.metrics.last_confirmed_interval(),
                    self.slots.front().map(|s| s.due),
                )
            {
                for slot in self.slots.iter_mut().take_while(|s| s.paced_tick().is_some()) {
                    slot.due += shift;
                }
                if let Some(end) = self.real_due.as_mut() {
                    *end += shift;
                }
                if let Some(trace) = &self.metrics.trace {
                    trace.record(
                        "scanout_correction_us",
                        qpc,
                        sample.present_id.into(),
                        None,
                        shift.as_micros() as u64,
                    );
                }
            }
            if self.metrics.value.display_lock.confirmed != confirmed {
                self.lock_has_confirmed = true;
                self.lock_miss_streak = 0;
            } else if self.metrics.value.display_lock.missed != misses {
                self.lock_miss_streak = self.lock_miss_streak.saturating_add(1);
            }
            if let Some(sync) = &self.audio_sync
                && displayed.is_some()
            {
                self.video_delay.observe(sync, now, None, displayed);
            }
        }
        if self.lock_miss_streak >= 3 && self.lock_recovery.can_try(now) {
            self.lock_miss_streak = 0;
            self.lock_recovery = if self.lock_has_confirmed {
                LockRecovery::RetryAt(now + LOCK_RETRY)
            } else {
                LockRecovery::AwaitDisplayChange
            };
            self.metrics.value.display_lock.suspensions += 1;
            self.fallback_display_lock(now);
        }
    }

    fn reset_timing(&mut self) {
        self.gpu.reset_flow_history();
        self.discard_render_history();
        self.reset_display_timing();
        self.cadence.reset();
        self.noise = NoiseProfile::default();
    }

    fn discard_render_history(&mut self) {
        if let Some(generator) = &self.pair {
            generator.reset_history();
        }
        self.cancel_slots();
        self.latest_frame = None;
        self.last_sample = None;
        self.last_input_pts = None;
        self.balance_switch = None;
        self.fixed_rate = FixedRate::default();
        self.redraw_pending = false;
        self.last_real = None;
        self.last_xess = None;
        self.pace_vrr = false;
        self.real_due = None;
        self.quarter_feedback = Default::default();
        self.file_timing = Default::default();
        self.pair_clock = LivePairClock::default();
        self.preview = preview::Clock::default();
        self.competitive_budget = CompetitiveBudget::default();
        self.last_generated_source = None;
        self.consecutive_generated_sources = 0;
    }

    fn reset_display_timing(&mut self) {
        self.display_cost = Default::default();
        self.file_timing = Default::default();
        self.pair_clock.burst = BurstBudget::default();
        self.pair_clock.last_pair_grid = None;
        self.metrics.reset_present_history();
        self.reset_display_feedback();
    }

    fn reset_display_feedback(&mut self) {
        self.reset_preview();
        self.pair_clock.fractional = Default::default();
        self.four_confirmed = false;
        self.quarter_feedback = Default::default();
        self.pair_clock.pacer = ScanoutPacer::default();
        self.fallback_display_lock(Instant::now());
        self.metrics.value.display_refresh_hz = None;
        self.scanout_hold = None;
        self.present_blocked = false;
        self.video_delay.reset_samples();
    }

    fn reset_lock_feedback(&mut self) {
        self.lock_miss_streak = 0;
        self.lock_has_confirmed = false;
        self.lock_recovery = LockRecovery::default();
    }

    fn fallback_display_lock(&mut self, now: Instant) {
        self.last_locked_refresh = None;
        if !self.slots.iter().any(|slot| slot.locked.is_some()) {
            return;
        }
        // Losing the absolute refresh grid invalidates preblits, not the
        // interpolation jobs. Preserve their original hard deadlines.
        for slot in &mut self.slots {
            if slot.locked.take().is_some() {
                slot.prepared = None;
                slot.due = now;
            }
        }
        self.metrics.value.display_lock.fallbacks += 1;
        self.present_blocked = false;
    }

    fn replace_slots(&mut self) {
        // A settings change or seek is not queue pressure.
        if self.present_blocked && !self.slots.is_empty() {
            self.metrics.value.fallbacks.note(Reason::BusyDisplay);
        }
        for _ in &self.slots {
            self.metrics.value.fallbacks.hit(Reason::Queue);
        }
        self.cancel_slots();
    }

    fn cancel_slots(&mut self) {
        if let Some(generator) = &self.pair
            && self.slots.iter().any(|slot| slot.submitted && slot.generated.is_none())
        {
            generator.discard();
        }
        for slot in &self.slots {
            if slot.previous.is_none()
                && let Some(frame) = &slot.reference.reflex
            {
                frame.abandon();
            }
            if let (Some(xess), Some(id)) = (&self.xess, slot.xess_id) {
                xess.abandon_frame(id);
            }
        }
        self.metrics.value.skipped += self.slots.len() as u64;
        self.slots.clear();
    }
}

#[cfg(test)]
mod tests;
