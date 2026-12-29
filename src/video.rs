use crate::settings::DedupMode;
use std::{
    collections::VecDeque,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HANDLE,
    System::Threading::{CreateEventW, SetEvent},
};
use windows_core::PCWSTR;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Rate {
    pub num: u32,
    pub den: u32,
}

impl Rate {
    pub const FPS_60: Self = Self { num: 60, den: 1 };
    pub const FPS_5994: Self = Self { num: 60_000, den: 1001 };
    pub const FPS_120: Self = Self { num: 120, den: 1 };
    pub const FPS_11988: Self = Self { num: 120_000, den: 1001 };

    pub fn ratio(num: u32, den: u32) -> Option<Self> {
        if num == 0 || den == 0 {
            return None;
        }
        let (mut a, mut b) = (num, den);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        Some(Self { num: num / a, den: den / a })
    }

    pub fn time(self, index: u64) -> Duration {
        Duration::from_nanos((index as u128 * self.den as u128 * 1_000_000_000 / self.num as u128) as u64)
    }

    pub fn period(self) -> Duration {
        self.time(1)
    }

    pub fn fps(self) -> f64 {
        f64::from(self.num) / f64::from(self.den)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum PixelFormat {
    Nv12,
    Yuy2,
    Uyvy,
    Rgb24,
    Rgb32,
    Argb32,
    P010,
    Y210,
}

impl PixelFormat {
    pub const ALL: [Self; 8] =
        [Self::Nv12, Self::Yuy2, Self::Uyvy, Self::Rgb24, Self::Rgb32, Self::Argb32, Self::P010, Self::Y210];

    pub fn label(self) -> &'static str {
        ["NV12", "YUY2", "UYVY", "RGB24", "RGB32", "ARGB32", "P010", "Y210"][self as usize]
    }

    // Prefer smaller native transfers. At equal size P010 has a directly
    // readable luma plane, and packed RGB32 avoids Y210 chroma reconstruction.
    // The enum values themselves are part of the GPU upload ABI.
    pub fn capture_priority(self) -> u8 {
        match self {
            Self::Nv12 => 0,
            Self::Yuy2 => 1,
            Self::Uyvy => 2,
            Self::P010 => 3,
            Self::Rgb24 => 4,
            Self::Rgb32 => 5,
            Self::Argb32 => 6,
            Self::Y210 => 7,
        }
    }

    pub fn ten_bit(self) -> bool {
        matches!(self, Self::P010 | Self::Y210)
    }

    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Nv12 => 1,
            Self::Yuy2 | Self::Uyvy | Self::P010 => 2,
            Self::Rgb24 => 3,
            Self::Rgb32 | Self::Argb32 | Self::Y210 => 4,
        }
    }

    fn luma(self, bytes: &[u8], offset: usize) -> u8 {
        match self {
            Self::Nv12 | Self::Yuy2 => bytes[offset],
            Self::P010 | Self::Y210 | Self::Uyvy => bytes[offset + 1],
            _ => {
                let b = u32::from(bytes[offset]);
                let g = u32::from(bytes[offset + 1]);
                let r = u32::from(bytes[offset + 2]);
                ((19 * b + 183 * g + 54 * r) >> 8) as u8
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Transfer {
    #[default]
    Sdr,
    Pq,
    Hlg,
}

// Matches native/dovi.h and carries the decoded reshaping data to the GPU.
#[repr(C)]
#[derive(Clone, PartialEq)]
pub(crate) struct DoviMapping(pub [f32; 609]);

// Per-sample values shared by FFmpeg and Media Foundation. Only incompatible
// color changes reset interpolation history.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub(crate) struct ColorInfo {
    pub matrix: u32,
    pub primaries: u32,
    pub metadata: u32,
    pub max_cll: u32,
    pub mastering_peak: u32,
    pub scene_peak: u32,
    pub chroma_location: u32, // AVChromaLocation, zero if untagged
}

impl ColorInfo {
    pub const HDR10_PLUS: u32 = 1;
    pub const DOLBY_VISION: u32 = 2;
    pub const PROFILE5: u32 = 4;

    pub fn breaks_hdr_history(self, next: Self) -> bool {
        // A transfer change is handled by VideoFormat. Re-seed interpolation
        // across incompatible color encodings or large scene changes only.
        if self.matrix != next.matrix
            || self.primaries != next.primaries
            || self.chroma_location != next.chroma_location
            || (self.metadata ^ next.metadata) & Self::PROFILE5 != 0
        {
            return true;
        }
        let a = self.scene_peak;
        let b = next.scene_peak;
        a > 0 && b > 0 && a.max(b) > a.min(b).saturating_mul(2)
    }

    pub fn peak(self, transfer: Transfer) -> u32 {
        if transfer == Transfer::Hlg {
            return 1000;
        }
        [self.scene_peak, self.max_cll, self.mastering_peak]
            .into_iter()
            .find(|value| (1..=10000).contains(value))
            .unwrap_or(1000)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VideoFormat {
    pub width: u32,
    pub height: u32,
    pub rate: Rate,
    pub pixel: PixelFormat,
    pub full_range: bool,
    pub transfer: Transfer,
}

impl VideoFormat {
    pub fn is_hdr(self) -> bool {
        self.transfer != Transfer::Sdr
    }

    pub fn byte_len(self) -> usize {
        let pixels = self.width as usize * self.height as usize;
        match self.pixel {
            PixelFormat::Nv12 => pixels * 3 / 2,
            PixelFormat::P010 => pixels * 3,
            _ => pixels * self.pixel.bytes_per_pixel(),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct BufferPool(Arc<Mutex<Vec<Vec<u8>>>>);

impl BufferPool {
    pub fn buffer(&self, len: usize) -> Pixels {
        let mut bytes = self.0.lock().unwrap().pop().unwrap_or_default();
        bytes.resize(len, 0);
        Pixels {
            bytes,
            color: ColorInfo::default(),
            dovi: None,
            surface: None,
            decode: Default::default(),
            pool: self.clone(),
        }
    }
}

pub(crate) struct Pixels {
    pub bytes: Vec<u8>,
    pub color: ColorInfo,
    pub dovi: Option<Box<DoviMapping>>,
    pub surface: Option<crate::file_playback::Surface>,
    pub decode: crate::file_playback::DecodeStats,
    pool: BufferPool,
}

impl Drop for Pixels {
    fn drop(&mut self) {
        let mut pool = self.pool.0.lock().unwrap();
        if pool.len() < 4 {
            pool.push(std::mem::take(&mut self.bytes));
        }
    }
}

#[derive(Clone)]
pub(crate) struct CaptureFrame {
    // Scheduled release on the file playback clock, independent of copy or decoder jitter.
    pub file_release: Option<Instant>,
    pub format: VideoFormat,
    pub sequence: u64,
    pub pts: Duration,
    pub arrival: Instant,
    pub copy_time: Duration,
    pub pixels: Arc<Pixels>,
}

impl CaptureFrame {
    pub fn follows(&self, previous: &Self) -> bool {
        self.format == previous.format && self.follows_pts(previous.pts)
    }

    fn follows_pts(&self, previous_pts: Duration) -> bool {
        self.pts > previous_pts && self.pts - previous_pts <= Duration::from_millis(250)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    Waiting,
    Live,
    Lost,
    Error,
}

struct Incoming {
    latest: Option<CaptureFrame>,
    folded: u8,
    older: Option<(CaptureFrame, u8)>,
    discontinuity: bool,
    signal: Signal,
    replaced: u64,
    captured: u64,
    detail: String,
}

impl Incoming {
    fn front(&self) -> Option<(&CaptureFrame, u8)> {
        self.older
            .as_ref()
            .map(|(frame, n)| (frame, *n))
            .or_else(|| self.latest.as_ref().map(|frame| (frame, self.folded)))
    }
}

struct FileDevice {
    detect_cuts: std::sync::atomic::AtomicBool,
    tx: std::sync::mpsc::SyncSender<Option<crate::gpu::DecodeDevice>>,
    rx: Mutex<std::sync::mpsc::Receiver<Option<crate::gpu::DecodeDevice>>>,
}

pub(crate) struct Feed {
    device: Option<FileDevice>,
    incoming: Mutex<Incoming>,
    dedup: AtomicU8,
    event: Option<OwnedHandle>,
    pub trace: Option<Arc<crate::latency_trace::LatencyTrace>>,
    pub file: bool,
}

pub(crate) struct Sample {
    pub frame: Option<CaptureFrame>,
    pub folded: u8,
    pub discontinuity: bool,
    pub signal: Signal,
    pub replaced: u64,
    pub captured: u64,
    pub detail: String,
}

impl Feed {
    pub fn new(trace: Option<Arc<crate::latency_trace::LatencyTrace>>) -> Self {
        Self {
            dedup: AtomicU8::new(DedupMode::Off as u8),
            incoming: Mutex::new(Incoming {
                latest: None,
                folded: 0,
                older: None,
                discontinuity: false,
                signal: Signal::Waiting,
                replaced: 0,
                captured: 0,
                detail: String::new(),
            }),
            event: unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
                .ok()
                .map(|handle| unsafe { OwnedHandle::from_raw_handle(handle.0) }),
            trace,
            device: None,
            file: false,
        }
    }

    pub fn for_file(trace: Option<Arc<crate::latency_trace::LatencyTrace>>) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        Self {
            file: true,
            device: Some(FileDevice { detect_cuts: Default::default(), tx, rx: Mutex::new(rx) }),
            ..Self::new(trace)
        }
    }

    pub fn set_file_history(&self, settings: crate::settings::Settings) {
        if let Some(device) = &self.device {
            device.detect_cuts.store(
                settings.generation_enabled
                    || settings.neural_rendering
                    || settings.flow_overlay
                    || settings.white_balance != crate::settings::WhiteBalance::Off,
                Ordering::Relaxed,
            );
        }
    }

    pub fn needs_file_history(&self) -> bool {
        self.device.as_ref().is_some_and(|device| device.detect_cuts.load(Ordering::Relaxed))
    }

    pub fn share_decoder_device(&self, gpu: &crate::gpu::Gpu) {
        if let Some(device) = &self.device {
            let _ = device.tx.try_send(Some(gpu.decode_device()));
        }
    }

    pub fn decoder_unavailable(&self) {
        if let Some(device) = &self.device {
            let _ = device.tx.try_send(None);
        }
    }

    // A timeout only expires the startup budget. Leave the receiver intact
    // for the next natural seek, restart or playback-speed boundary.
    pub fn decoder_device(
        &self,
        wait: Duration,
    ) -> Result<Option<crate::gpu::DecodeDevice>, std::sync::mpsc::RecvTimeoutError> {
        let Some(device) = &self.device else { return Ok(None) };
        device.rx.lock().unwrap().recv_timeout(wait)
    }

    pub fn set_dedup(&self, mode: DedupMode) {
        let mut incoming = self.incoming.lock().unwrap();
        if self.dedup.swap(mode as u8, Ordering::Relaxed) != mode as u8 {
            incoming.older = None;
            incoming.folded = 0;
        }
    }

    pub fn dedup_mode(&self, rate: Rate) -> DedupMode {
        if self.file {
            DedupMode::Off
        } else {
            DedupMode::ALL[self.dedup.load(Ordering::Relaxed) as usize].for_rate(rate)
        }
    }

    pub fn discontinuity(&self) {
        let mut incoming = self.incoming.lock().unwrap();
        incoming.discontinuity = true;
        incoming.latest = None;
        incoming.folded = 0;
        incoming.older = None;
        drop(incoming);
        self.wake();
    }

    pub fn push(&self, frame: CaptureFrame) {
        if let Some(trace) = &self.trace {
            let at = trace.instant(frame.arrival);
            trace.record("capture", at, frame.sequence, None, frame.pts.as_micros() as u64);
            trace.record("copy_done", at + trace.ticks(frame.copy_time), frame.sequence, None, 0);
        }
        let mut incoming = self.incoming.lock().unwrap();
        incoming.captured += 1;
        // Only explicit sampling modes may keep a second content run. Fold
        // adjacent aliases without comparing large images on the capture thread.
        let stride = self.dedup_mode(frame.format.rate).stride();
        let folds = incoming.folded;
        let continuous = incoming.latest.as_ref().is_some_and(|prior| {
            let delta = frame.sequence.checked_sub(prior.sequence);
            delta == Some(u64::from(folds) + 1)
                && frame.follows(prior)
                && (frame.pts - prior.pts).abs_diff(frame.format.rate.time(u64::from(folds) + 1))
                    <= frame.format.rate.period() / 3
                && !prior.pixels.color.breaks_hdr_history(frame.pixels.color)
        });
        let fold = continuous
            && stride.is_some_and(|n| u32::from(folds) + 1 < n)
            && incoming.latest.as_ref().is_some_and(|prior| Arc::ptr_eq(&prior.pixels, &frame.pixels));
        let mut dropped = [None, None];
        if fold {
            incoming.folded += 1;
        } else {
            let old = incoming.latest.replace(frame);
            incoming.folded = 0;
            if continuous && stride.is_some() {
                dropped[0] = std::mem::replace(&mut incoming.older, old.map(|f| (f, folds))).map(|x| x.0);
            } else {
                dropped = [incoming.older.take().map(|x| x.0), old];
            }
        }
        incoming.replaced += dropped.iter().flatten().count() as u64;
        incoming.signal = Signal::Live;
        drop(incoming);
        if let Some(trace) = &self.trace {
            for replaced in dropped.iter().flatten() {
                trace.record("mailbox_replaced", crate::audio::qpc_now(), replaced.sequence, None, 0);
            }
        }
        self.wake();
    }

    pub fn signal(&self, signal: Signal, detail: String) {
        let mut incoming = self.incoming.lock().unwrap();
        incoming.signal = signal;
        incoming.detail = detail;
        incoming.latest = None;
        incoming.folded = 0;
        incoming.older = None;
        drop(incoming);
        self.wake();
    }

    pub fn event(&self) -> Option<HANDLE> {
        self.event.as_ref().map(|event| HANDLE(event.as_raw_handle()))
    }

    pub fn wake(&self) {
        if let Some(event) = self.event() {
            let _ = unsafe { SetEvent(event) };
        }
    }

    pub fn take<T>(&self, before_frame: Option<impl FnOnce(&CaptureFrame, u8) -> (T, bool)>) -> (Sample, Option<T>) {
        let mut incoming = self.incoming.lock().unwrap();
        let mut take_frame = true;
        let before = if !incoming.discontinuity
            && let (Some(before_frame), Some((candidate, folded))) = (before_frame, incoming.front())
        {
            let candidate = candidate.clone();
            drop(incoming);
            let (result, take_latest) = before_frame(&candidate, folded);
            incoming = self.incoming.lock().unwrap();
            // An updated span must be inspected again if the first decision
            // skipped the Reflex wait. A selected frame may reuse the wait.
            take_frame = take_latest
                || incoming.front().is_some_and(|(frame, n)| n == folded && frame.sequence == candidate.sequence);
            Some(result)
        } else {
            None
        };
        let (frame, folded) = if !take_frame {
            (None, 0)
        } else if let Some((first, n)) = incoming.older.take() {
            (Some(first), n)
        } else {
            (incoming.latest.take(), std::mem::take(&mut incoming.folded))
        };
        let sample = Sample {
            frame,
            folded,
            discontinuity: std::mem::take(&mut incoming.discontinuity),
            signal: incoming.signal,
            replaced: incoming.replaced,
            captured: incoming.captured,
            detail: incoming.detail.clone(),
        };
        let more = incoming.latest.is_some();
        drop(incoming);
        if more {
            self.wake();
        }
        (sample, before)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Repeat,
    DisplayMapping,
    Unique,
    Cut,
    GridSkip,
    Still,
    Resume,
}

mod fixed_rate;
pub(crate) use fixed_rate::{FixedRate, OutputTime, SamplingStats, Selection};

fn compare_luma_grid(a: &[u8], b: &[u8], threshold: u8) -> Change {
    let changed = a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) >= threshold).count();
    if changed * 3 > a.len() * 2 { Change::Cut } else { Change::Unique }
}

#[cfg(test)]
pub(crate) fn compare(prior: &CaptureFrame, next: &CaptureFrame, previous_input_pts: Duration, dedup: bool) -> Change {
    NoiseProfile::default().compare(prior, next, previous_input_pts, dedup)
}

// Learn only from full-image-verified, spatially scattered one-code changes.
// Even a trained source must retain isolated HUD edges and coherent motion.
#[derive(Clone, Copy, Default)]
pub(crate) struct NoiseProfile {
    quiet: u8,
}

impl NoiseProfile {
    pub fn compare(
        &mut self,
        prior: &CaptureFrame,
        next: &CaptureFrame,
        previous_input_pts: Duration,
        dedup: bool,
    ) -> Change {
        let mut scattered = false;
        let result = classify(prior, next, previous_input_pts, dedup, self.quiet >= 8, &mut scattered);
        match result {
            Change::Cut => self.quiet = 0,
            Change::Repeat if scattered => self.quiet = (self.quiet + 1).min(16),
            _ => self.quiet = self.quiet.saturating_sub(1),
        }
        result
    }
}

fn classify(
    prior: &CaptureFrame,
    next: &CaptureFrame,
    previous_input_pts: Duration,
    dedup: bool,
    trained: bool,
    scattered: &mut bool,
) -> Change {
    if prior.format != next.format || !next.follows_pts(previous_input_pts) {
        return Change::Cut;
    }
    let old = prior.pixels.color;
    let new = next.pixels.color;
    if old.breaks_hdr_history(new) {
        return Change::Cut;
    }
    // The mailbox may have replaced the first frame after a decoder reset.
    if next.pixels.decode.discontinuity
        || prior.pixels.decode.skipped != next.pixels.decode.skipped
        || prior.pixels.surface.is_some() != next.pixels.surface.is_some()
    {
        return Change::Cut;
    }
    let threshold = if next.format.full_range { 42u8 } else { 36u8 };
    if let (Some(a), Some(b)) = (&prior.pixels.surface, &next.pixels.surface) {
        // Only temporal file effects need a grid. A change of sampling mode
        // starts fresh history, even if the lookahead frame predates it.
        if a.luma.len() != b.luma.len() {
            return Change::Cut;
        }
        return compare_luma_grid(&a.luma, &b.luma, threshold);
    }
    let shared = Arc::ptr_eq(&prior.pixels, &next.pixels);
    let dedup = dedup && (shared || prior.pixels.dovi == next.pixels.dovi);
    let mapping_changed = old != new
        && next.format.is_hdr()
        && (old.peak(next.format.transfer) != new.peak(next.format.transfer)
            || (old.scene_peak > 0) != (new.scene_peak > 0));
    let previous = &prior.pixels.bytes;
    let current = &next.pixels.bytes;
    if dedup && (shared || previous == current) {
        return if mapping_changed { Change::DisplayMapping } else { Change::Repeat };
    }

    // A sparse luma scan is enough to recognize hard cuts. Deduplication also
    // checks the full packed image so a small HUD update is not missed.
    let format = next.format;
    let bytes_per_pixel = format.pixel.bytes_per_pixel();
    let stride = format.width as usize * bytes_per_pixel;
    // Bound the scan on large sources, keeping coverage across the image.
    let axis = |size: usize, count| {
        let stride = size.div_ceil(count).max(24).min(size).max(1);
        (stride / 3..size).step_by(stride)
    };
    let rows = axis(format.height as usize, 72);
    let cols = axis(format.width as usize, 128);
    let mut noise = 0usize;
    let total = rows.len() * cols.len();
    let mut changed = 0usize;
    let mut checked = 0usize;
    for row in rows {
        for col in cols.clone() {
            let offset = row * stride + col * bytes_per_pixel;
            let (delta, scale) = if format.pixel.ten_bit() {
                let sample = |p: &[u8]| u16::from_le_bytes([p[offset], p[offset + 1]]) >> 6;
                (sample(previous).abs_diff(sample(current)), 4)
            } else {
                (u16::from(format.pixel.luma(previous, offset).abs_diff(format.pixel.luma(current, offset))), 1)
            };
            changed += usize::from(delta >= u16::from(threshold) * scale);
            noise += usize::from(delta == 1);
        }
        checked += cols.len();
        if changed * 3 > total * 2 {
            return Change::Cut;
        }
        // Once a third is unchanged a cut is impossible. A sampled large
        // difference also rules out sensor noise, including in packed RGB.
        if (checked - changed) * 3 >= total && (!dedup || changed != 0) {
            return Change::Unique;
        }
    }
    *scattered = noise >= 4 && noise * 4 <= total;
    let limit = if trained && *scattered { 3 } else { 2 };
    if dedup
        && !mapping_changed
        && changed == 0
        && match format.pixel {
            PixelFormat::P010 | PixelFormat::Y210 => ten_bit_sensor_noise(previous, current, limit),
            _ => only_sensor_noise(previous, current, limit),
        }
    {
        return Change::Repeat;
    }
    Change::Unique
}

// P010 and Y210 carry ten-bit samples in bits 15..6. A one-step transition across
// a byte boundary (511 -> 512) must have the same cost as any other step.
fn ten_bit_sensor_noise(previous: &[u8], current: &[u8], limit: i64) -> bool {
    if previous.len() != current.len() || !previous.len().is_multiple_of(2) {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    let (previous, current) = {
        use std::arch::x86_64::*;
        let (a, ar) = previous.as_chunks::<16>();
        let (b, br) = current.as_chunks::<16>();
        for (x, y) in a.iter().zip(b) {
            // SSE2 is guaranteed on x86-64. Each unaligned load stays within
            // one 16-byte chunk. Reject coherent changes and isolated HUD edges.
            unsafe {
                let x = _mm_srli_epi16(_mm_loadu_si128(x.as_ptr().cast()), 6);
                let y = _mm_srli_epi16(_mm_loadu_si128(y.as_ptr().cast()), 6);
                let d = _mm_sub_epi16(_mm_max_epi16(x, y), _mm_min_epi16(x, y));
                if _mm_movemask_epi8(_mm_cmpgt_epi16(d, _mm_set1_epi16(1))) != 0
                    || _mm_cvtsi128_si64(_mm_sad_epu8(_mm_packus_epi16(d, _mm_setzero_si128()), _mm_setzero_si128()))
                        > limit
                {
                    return false;
                }
            }
        }
        (ar, br)
    };
    previous.chunks(16).zip(current.chunks(16)).all(|(a, b)| {
        let mut total = 0;
        let (old, _) = a.as_chunks::<2>();
        let (new, _) = b.as_chunks::<2>();
        old.iter().zip(new).all(|(&x, &y)| {
            let delta = (u16::from_le_bytes(x) >> 6).abs_diff(u16::from_le_bytes(y) >> 6);
            total += delta;
            delta <= 1 && i64::from(total) <= limit
        })
    })
}

fn only_sensor_noise(previous: &[u8], current: &[u8], limit: i64) -> bool {
    // Treat sparse one-code-value changes as noise. A bright pixel or a
    // coherent change within any local group remains a real frame.
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        let (previous_blocks, previous_tail) = previous.as_chunks::<16>();
        let (current_blocks, current_tail) = current.as_chunks::<16>();
        for (old, new) in previous_blocks.iter().zip(current_blocks) {
            let sad = unsafe {
                let a = _mm_loadu_si128(old.as_ptr().cast());
                let b = _mm_loadu_si128(new.as_ptr().cast());
                let delta = _mm_sub_epi8(_mm_max_epu8(a, b), _mm_min_epu8(a, b));
                if _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_subs_epu8(delta, _mm_set1_epi8(1)), _mm_setzero_si128()))
                    != 65535
                {
                    return false;
                }
                let sum = _mm_sad_epu8(a, b);
                (_mm_cvtsi128_si64(sum), _mm_cvtsi128_si64(_mm_srli_si128::<8>(sum)))
            };
            if sad.0 > limit || sad.1 > limit {
                return false;
            }
        }
        previous_tail.chunks(8).zip(current_tail.chunks(8)).all(|(a, b)| {
            a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 1)
                && a.iter().zip(b).map(|(x, y)| i64::from(x.abs_diff(*y))).sum::<i64>() <= limit
        })
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        previous.chunks(8).zip(current.chunks(8)).all(|(a, b)| {
            a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 1)
                && a.iter().zip(b).map(|(x, y)| i64::from(x.abs_diff(*y))).sum::<i64>() <= limit
        })
    }
}

pub(crate) struct Cadence {
    periods: VecDeque<Duration>,
    last: Option<Duration>,
}

impl Cadence {
    pub fn new() -> Self {
        Self { periods: VecDeque::with_capacity(9), last: None }
    }

    pub fn reset(&mut self) {
        self.periods.clear();
        self.last = None;
    }

    pub fn reanchor(&mut self, pts: Duration) {
        self.last = Some(pts);
    }

    pub fn observe(&mut self, pts: Duration) {
        if let Some(delta) = self.last.and_then(|last| pts.checked_sub(last))
            && !delta.is_zero()
            && delta < Duration::from_millis(250)
        {
            if self.periods.len() == 9 {
                self.periods.pop_front();
            }
            self.periods.push_back(delta);
        }
        self.last = Some(pts);
    }

    pub fn period(&self, fallback: Duration) -> Duration {
        if self.periods.is_empty() {
            return fallback;
        }
        let mut sorted = [Duration::ZERO; 9];
        for (slot, period) in sorted.iter_mut().zip(&self.periods) {
            *slot = *period;
        }
        sorted[..self.periods.len()].sort_unstable();
        sorted[self.periods.len() / 2]
    }

    pub fn file_period(&self, declared: Duration) -> Duration {
        // Millisecond file timestamps represent 30 fps with both 33 and 34 ms.
        // Average the intervals around the median so a held or missing frame
        // does not change the rate used to choose the interpolation multiplier.
        let tick = Duration::from_millis(1);
        let median = self.period(declared);
        let mut span = Duration::ZERO;
        let mut count = 0;
        for &interval in &self.periods {
            if interval.abs_diff(median) <= tick {
                span += interval;
                count += 1;
            }
        }
        if count == 0 || span.abs_diff(declared * count) <= tick { declared } else { span / count }
    }

    // A 24 fps source alternates between two and three capture ticks. With
    // nine samples its average alternates between 22/9 and 23/9 ticks, while
    // its median switches every frame. Keep the capture clock through both.
    pub fn smooth_span(&self, tick: Duration, multiplier: u32) -> Option<u32> {
        let mut longest = 0;
        let mut total = 0;
        let mut gaps = 0;
        let mut outlier = false;
        for &delta in &self.periods {
            // Stay on the grid through one missed sample. Repeated long
            // gaps still use the normal low-frame-rate path.
            let ticks = match (1..=4).find(|&n| delta.abs_diff(tick * n) <= tick / 4)? {
                4 if multiplier >= 4 => 4,
                4 if !outlier && self.periods.len() >= 5 => {
                    outlier = true;
                    3
                }
                4 => return None,
                n => n,
            };
            longest = longest.max(ticks);
            total += ticks;
            gaps += u32::from(ticks > 1);
        }
        let count = self.periods.len() as u32;
        if gaps == 0 || (count >= 5 && gaps == 1) || (multiplier == 2 && total * 3 > count * 8) {
            return None;
        }
        Some(longest)
    }
}

// Report the old display limits without changing the requested cadence.
pub(crate) fn display_limited(requested: u32, content: Duration, refresh: f64, fixed: bool) -> bool {
    let available = content.as_secs_f64() * refresh;
    let tolerance = if fixed && content.subsec_nanos().is_multiple_of(1_000_000) { 0.0005 * refresh } else { 0.0 };
    f64::from(requested) > (available + tolerance) * 1.0011
}

pub(crate) fn uneven_cadence(requested: u32, content: Duration, refresh: f64) -> bool {
    let available = content.as_secs_f64() * refresh;
    let even = |m| {
        let divisor = available / f64::from(m);
        divisor >= 1.0 / 1.0011 && (divisor - divisor.round()).abs() < 0.035
    };
    !even(requested) && (2..requested).any(even)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_history_tracks_scene_changes_without_resetting_for_small_peak_updates() {
        let hdr = ColorInfo { scene_peak: 800, metadata: ColorInfo::HDR10_PLUS, ..Default::default() };
        assert!(!hdr.breaks_hdr_history(ColorInfo { scene_peak: 805, ..hdr }));
        assert!(hdr.breaks_hdr_history(ColorInfo { scene_peak: 4000, ..hdr }));
        assert!(hdr.breaks_hdr_history(ColorInfo { metadata: ColorInfo::PROFILE5, ..hdr }));
        assert!(!hdr.breaks_hdr_history(ColorInfo { scene_peak: 0, ..hdr }));
    }

    #[test]
    fn fractional_source_does_not_drift() {
        assert_eq!(Rate::FPS_5994.time(60_000), Duration::from_secs(1001));
        assert_eq!(Rate::FPS_60.time(3600), Duration::from_secs(60));
    }

    #[test]
    fn half_rate_mailbox_retains_the_first_timestamp_through_a_reflex_wait() {
        let feed = Feed::new(None);
        feed.set_dedup(DedupMode::HalfRate);
        let pool = BufferPool::default();
        let format = VideoFormat {
            width: 8,
            height: 8,
            rate: Rate::FPS_5994,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Default::default(),
        };
        let mut first = CaptureFrame {
            file_release: None,
            format,
            sequence: 7,
            pts: format.rate.time(7),
            arrival: Instant::now(),
            copy_time: Duration::ZERO,
            pixels: Arc::new(pool.buffer(format.byte_len())),
        };
        feed.push(first.clone());
        let (sample, _) = feed.take(Some(|_: &CaptureFrame, folded: u8| {
            assert_eq!(folded, 0);
            first.sequence = 8;
            first.pts = format.rate.time(8);
            feed.push(first);
            ((), false)
        }));
        assert!(sample.frame.is_none());
        let (sample, _) = feed.take(Some(|_: &CaptureFrame, folded: u8| ((), folded != 0)));
        let retained = sample.frame.unwrap();
        assert_eq!(sample.folded, 1);
        assert_eq!((retained.sequence, retained.pts, sample.replaced), (7, format.rate.time(7), 0));
        assert!(feed.take::<()>(None::<fn(&CaptureFrame, u8) -> ((), bool)>).0.frame.is_none());
    }

    #[test]
    fn pre_frame_wait_can_receive_a_newer_frame() {
        let feed = Feed::new(None);
        let pool = BufferPool::default();
        let format = VideoFormat {
            width: 8,
            height: 8,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Default::default(),
        };
        let frame = |sequence| CaptureFrame {
            file_release: None,
            format,
            sequence,
            pts: format.rate.time(sequence),
            arrival: Instant::now(),
            copy_time: Duration::ZERO,
            pixels: Arc::new(pool.buffer(format.byte_len())),
        };
        let (empty, started) = feed.take(Some(|_: &CaptureFrame, _| (true, true)));
        assert!(empty.frame.is_none());
        assert_eq!(started, None);

        feed.push(frame(1));
        let (latest, started) = feed.take(Some(|_: &CaptureFrame, _| {
            feed.push(frame(2));
            (true, true)
        }));
        assert_eq!(latest.frame.unwrap().sequence, 2);
        assert_eq!(started, Some(true));
        assert_eq!(latest.replaced, 1);

        feed.push(frame(3));
        let (duplicate, _) = feed.take(Some(|_: &CaptureFrame, _| {
            feed.push(frame(4));
            ((), false)
        }));
        assert!(duplicate.frame.is_none());
        let (latest, _) = feed.take(Some(|_: &CaptureFrame, _| ((), true)));
        assert_eq!(latest.frame.unwrap().sequence, 4);
    }

    #[test]
    fn seeking_clears_the_pending_frame_and_reports_the_discontinuity_once() {
        let feed = Feed::for_file(None);
        let pool = BufferPool::default();
        let format = VideoFormat {
            width: 8,
            height: 8,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Default::default(),
        };
        let frame = |sequence, pts| CaptureFrame {
            file_release: None,
            format,
            sequence,
            pts,
            arrival: Instant::now(),
            copy_time: Duration::ZERO,
            pixels: Arc::new(pool.buffer(format.byte_len())),
        };
        feed.push(frame(1, Duration::from_secs(14)));
        feed.discontinuity();
        feed.push(frame(2, Duration::from_secs(5)));
        let inspect = |_: &CaptureFrame, _| (true, true);
        let (sample, inspected) = feed.take(Some(inspect));
        assert_eq!(sample.frame.unwrap().sequence, 2);
        assert_eq!(sample.replaced, 0);
        assert!(sample.discontinuity);
        assert_eq!(inspected, None);
        assert!(!feed.take(Some(inspect)).0.discontinuity);
    }

    #[test]
    fn p010_compares_words_including_chroma_and_tail() {
        let source = (511u16 << 6).to_le_bytes().repeat(11);
        let mut noise = source.clone();
        for i in [0, 7, 10] {
            noise[i * 2..i * 2 + 2].copy_from_slice(&(512u16 << 6).to_le_bytes());
        }
        noise[4] |= 63;
        assert!(ten_bit_sensor_noise(&source, &noise, 2));
        noise[8..10].copy_from_slice(&(510u16 << 6).to_le_bytes());
        assert!(!ten_bit_sensor_noise(&source, &noise, 2));
        let mut hud = source.clone();
        hud[20..].copy_from_slice(&(513u16 << 6).to_le_bytes());
        assert!(!ten_bit_sensor_noise(&source, &hud, 2));
        assert!(!ten_bit_sensor_noise(&source, &source[1..], 2));
    }

    #[test]
    fn vrr_has_a_bounded_rounding_margin() {
        assert!(display_limited(2, Duration::from_secs_f64(1.0 / 60.4), 120.0, false));
        assert!(!display_limited(2, Rate::FPS_60.period(), 119.88, false));
        let thirty = Duration::from_secs_f64(1.0 / 30.0);
        assert!(!display_limited(3, thirty, 120.0, true));
        assert!(uneven_cadence(3, thirty, 120.0));
        assert!(!uneven_cadence(4, thirty, 120.0));
    }

    #[test]
    fn keeps_first_frame_and_small_hud_changes() {
        let pool = BufferPool::default();
        let format = VideoFormat {
            width: 64,
            height: 64,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Default::default(),
        };
        let frame = |sequence, value| {
            let mut pixels = pool.buffer(format.byte_len());
            pixels.bytes[190] = value;
            CaptureFrame {
                file_release: None,
                format,
                sequence,
                pts: format.rate.time(sequence),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            }
        };
        let first = frame(0, 20);
        assert_eq!(compare(&first, &frame(1, 20), first.pts, true), Change::Repeat);
        assert_eq!(compare(&first, &frame(7, 20), first.pts, true), Change::Repeat);
        assert_eq!(compare(&first, &frame(7, 25), first.pts, true), Change::Unique);
        assert_eq!(compare(&first, &frame(7, 20), first.pts, false), Change::Unique);
        assert_eq!(compare(&first, &frame(20, 20), first.pts, true), Change::Cut);
    }

    #[test]
    fn file_decode_wait_budget_does_not_consume_a_late_message() {
        let feed = Feed::for_file(None);
        assert!(matches!(feed.decoder_device(Duration::ZERO), Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
        feed.decoder_unavailable();
        assert!(matches!(feed.decoder_device(Duration::ZERO), Ok(None)));
    }

    #[test]
    fn file_decode_observes_device_creation_failure_without_waiting_for_timeout() {
        let feed = Feed::for_file(None);
        feed.decoder_unavailable();
        let message = feed.device.as_ref().unwrap().rx.lock().unwrap().try_recv();
        assert!(matches!(message, Ok(None)));
    }

    #[test]
    fn hardware_scene_samples_keep_the_strict_cut_threshold() {
        assert_eq!(compare_luma_grid(&[], &[], 42), Change::Unique);
        assert_eq!(compare_luma_grid(&[0; 3], &[42, 42, 41], 42), Change::Unique);
        assert_eq!(compare_luma_grid(&[0; 3], &[42; 3], 42), Change::Cut);
        let feed = Feed::for_file(None);
        let mut settings = crate::settings::Settings {
            generation_enabled: false,
            neural_rendering: false,
            flow_overlay: false,
            white_balance: crate::settings::WhiteBalance::Off,
            ..Default::default()
        };
        feed.set_file_history(settings);
        assert!(!feed.needs_file_history());
        settings.generation_enabled = true;
        feed.set_file_history(settings);
        assert!(feed.needs_file_history());
    }

    #[test]
    fn scattered_noise_requires_history_and_never_masks_hud_edges() {
        let pool = BufferPool::default();
        let format = VideoFormat {
            width: 240,
            height: 120,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Default::default(),
        };
        let make = |seq: u64, count: usize, tail: u8, fill: u8| {
            let mut pixels = pool.buffer(format.byte_len());
            pixels.bytes.fill(fill);
            for x in [8, 32, 56, 80, 104] {
                pixels.bytes[8 * 240 + x] += 1;
            }
            for byte in &mut pixels.bytes[..count] {
                *byte += 1;
            }
            *pixels.bytes.last_mut().unwrap() = tail;
            CaptureFrame {
                file_release: None,
                format,
                sequence: seq,
                pts: format.rate.time(seq),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            }
        };
        let mut first = make(0, 0, 0, 0);
        Arc::get_mut(&mut first.pixels).unwrap().bytes.fill(0);
        let mut profile = NoiseProfile::default();
        let read = |profile: &mut NoiseProfile, seq, count, tail, fill| {
            profile.compare(&first, &make(seq, count, tail, fill), format.rate.time(seq - 1), true)
        };
        assert_eq!(read(&mut profile, 1, 3, 0, 0), Change::Unique);
        for i in 2..10 {
            assert_eq!(read(&mut profile, i, 1, 0, 0), Change::Repeat);
        }
        assert_eq!(read(&mut profile, 10, 3, 0, 0), Change::Repeat);
        assert_eq!(read(&mut profile, 11, 3, 2, 0), Change::Unique);
        assert_eq!(read(&mut profile, 12, 0, 0, 36), Change::Cut);
        assert_eq!(read(&mut profile, 13, 3, 0, 0), Change::Unique);
    }

    #[test]
    fn sparse_scan_keeps_the_strict_cut_threshold_and_checks_unsampled_pixels() {
        let pool = BufferPool::default();
        for pixel in PixelFormat::ALL {
            let format = VideoFormat {
                width: 72,
                height: 72,
                rate: Rate::FPS_60,
                pixel,
                full_range: false,
                transfer: Default::default(),
            };
            let make = |count: usize, tail: u8| {
                let mut pixels = pool.buffer(format.byte_len());
                pixels.bytes.fill(0);
                let stride = pixel.bytes_per_pixel();
                for index in 0..count {
                    // Start at the bottom so a late majority must still count.
                    let offset = ((56 - index / 3 * 24) * 72 + 8 + index % 3 * 24) * stride;
                    pixels.bytes[offset..offset + stride].fill(42);
                }
                *pixels.bytes.last_mut().unwrap() = tail;
                CaptureFrame {
                    file_release: None,
                    format,
                    sequence: 1,
                    pts: format.rate.period(),
                    arrival: Instant::now(),
                    copy_time: Duration::ZERO,
                    pixels: Arc::new(pixels),
                }
            };
            let first = CaptureFrame { pts: Duration::ZERO, ..make(0, 0) };
            for dedup in [false, true] {
                assert_eq!(compare(&first, &make(6, 0), first.pts, dedup), Change::Unique, "{pixel:?}");
                assert_eq!(compare(&first, &make(7, 0), first.pts, dedup), Change::Cut, "{pixel:?}");
            }
            // A high-byte delta of 1 represents four ten-bit code values.
            let tiny = if pixel.ten_bit() { Change::Unique } else { Change::Repeat };
            assert_eq!(compare(&first, &make(0, 1), first.pts, true), tiny);
            assert_eq!(compare(&first, &make(0, 8), first.pts, true), Change::Unique);
        }
    }

    #[test]
    fn smooth_cadence_keeps_mixed_capture_ticks_and_releases_native_rate() {
        for rate in [Rate::FPS_60, Rate::FPS_5994] {
            for (fps, span) in
                [(20, None), (24, Some(3)), (25, Some(3)), (30, Some(2)), (32, Some(2)), (40, Some(2)), (60, None)]
            {
                let mut cadence = Cadence::new();
                for i in 0_u64..80 {
                    cadence.observe(rate.time((i * 60).div_ceil(fps)));
                    if i >= 9 {
                        assert_eq!(cadence.smooth_span(rate.period(), 2), span, "{fps} fps at {i}");
                    }
                }
            }
            let mut cadence = Cadence::new();
            for i in 0..=20 {
                if i != 9 {
                    cadence.observe(rate.time(i));
                }
                assert_eq!(cadence.smooth_span(rate.period(), 2), None);
            }
        }
    }

    #[test]
    fn smooth_cadence_absorbs_a_single_missed_sample() {
        let rate = Rate::FPS_60;
        let mut cadence = Cadence::new();
        for t in [0, 2, 4, 6, 8, 12, 13, 15] {
            cadence.observe(rate.time(t));
        }
        assert_eq!(cadence.smooth_span(rate.period(), 2), Some(3));
        cadence.observe(rate.time(19));
        assert_eq!(cadence.smooth_span(rate.period(), 2), None);
    }

    #[test]
    fn smooth_long_gaps_require_an_appropriate_multiplier() {
        for rate in [Rate::FPS_60, Rate::FPS_5994] {
            for spacing in 3..=4 {
                let mut cadence = Cadence::new();
                for i in 0..=12 {
                    cadence.observe(rate.time(i * spacing));
                }
                for multiplier in 2..=4 {
                    let expected = (multiplier >= spacing as u32).then_some(spacing as u32);
                    assert_eq!(cadence.smooth_span(rate.period(), multiplier), expected);
                }
            }
        }
    }

    #[test]
    fn cadence_uses_real_intervals() {
        let mut cadence = Cadence::new();
        for millis in [0, 33, 67, 117, 150, 183, 233] {
            cadence.observe(Duration::from_millis(millis));
        }
        assert_eq!(cadence.period(Duration::ZERO), Duration::from_millis(34));
        let ms = Duration::from_millis;
        assert!(display_limited(4, ms(33), 60.0, true));
    }

    #[test]
    fn file_timestamps_rounded_to_milliseconds_keep_the_requested_multiplier() {
        for (rate, refresh) in [
            (Rate { num: 30, den: 1 }, 59.94),
            (Rate { num: 30_000, den: 1001 }, 59.94),
            (Rate { num: 24_000, den: 1001 }, 48.0),
            (Rate::FPS_60, 119.88),
        ] {
            let mut cadence = Cadence::new();
            for frame in 0..120 {
                let pts = Duration::from_millis((rate.time(frame).as_micros() as u64 + 500) / 1000);
                cadence.observe(pts);
                assert_eq!(cadence.file_period(rate.period()), rate.period());
                assert!(!display_limited(2, cadence.file_period(rate.period()), refresh, true));
            }
        }
    }

    #[test]
    fn file_cadence_uses_observed_timing_when_the_stream_rate_changes() {
        let mut cadence = Cadence::new();
        let declared = Rate { num: 30, den: 1 }.period();
        let ms = Duration::from_millis;
        for pts in [0, 33, 67, 100, 133, 200, 233, 267, 300] {
            cadence.observe(ms(pts));
        }
        assert_eq!(cadence.file_period(declared), declared);
        for n in 1..=12 {
            cadence.observe(ms(300 + n * 20));
        }
        assert_eq!(cadence.file_period(declared), ms(20));
        assert!(display_limited(2, cadence.file_period(declared), 60.0, true));
        cadence.reset();
        assert_eq!(cadence.file_period(declared), declared);
    }
}
