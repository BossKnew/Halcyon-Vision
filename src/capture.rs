use crate::{
    audio::{self, AvSync, EmbeddedClock, Packet},
    capture_settings::{AudioChoice, CaptureMode, CaptureSettings},
    video::{BufferPool, CaptureFrame, ColorInfo, Feed, PixelFormat, Pixels, Rate, Signal, Transfer, VideoFormat},
};
use std::{
    ptr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::SyncSender,
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Media::MediaFoundation::*,
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
};
use windows_core::{Error, GUID, HRESULT, Interface, PWSTR, Ref, Result, implement};

const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

pub(crate) struct MediaFoundation;

impl MediaFoundation {
    pub fn start() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(error);
            }
        }
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

pub(crate) struct Input {
    pub id: String,
    pub name: String,
    activation: IMFActivate,
}

pub(crate) fn inputs() -> Result<Vec<Input>> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.unwrap();
        attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let mut array = ptr::null_mut();
        let mut count = 0;
        MFEnumDeviceSources(&attributes, &mut array, &mut count)?;
        let mut devices = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            let activation = ptr::read(array.add(index)).unwrap();
            let name = activation_string(&activation, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                .unwrap_or_else(|| "Video capture device".into());
            let id = activation_string(&activation, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)
                .unwrap_or_else(|| name.clone());
            devices.push(Input { id, name, activation });
        }
        CoTaskMemFree(Some(array.cast()));
        Ok(devices)
    }
}

fn activation_string(activation: &IMFActivate, key: &GUID) -> Option<String> {
    unsafe {
        let (mut text, mut length) = (PWSTR::null(), 0);
        activation.GetAllocatedString(key, &mut text, &mut length).ok()?;
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text.0, length as usize));
        CoTaskMemFree(Some(text.0.cast()));
        Some(value)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Capabilities {
    pub modes: Vec<CaptureMode>,
    pub embedded_audio: bool,
}

struct NativeTypes {
    video: Vec<(CaptureMode, IMFMediaType)>,
    audio: Vec<(u32, PcmFormat, IMFMediaType)>,
}

impl NativeTypes {
    fn read(reader: &IMFSourceReader, source: &IMFMediaSource) -> Self {
        let video = native_types(reader, VIDEO_STREAM)
            .filter_map(|media| Some((media_format(&media).ok()?.format.into(), media)))
            .collect();
        let streams = unsafe {
            source.CreatePresentationDescriptor().and_then(|descriptor| descriptor.GetStreamDescriptorCount())
        };
        let audio = streams
            .into_iter()
            .flat_map(|count| 0..count)
            .filter(|&stream| {
                unsafe { reader.GetNativeMediaType(stream, 0).and_then(|media| media.GetGUID(&MF_MT_MAJOR_TYPE)) }
                    .is_ok_and(|major| major == MFMediaType_Audio)
            })
            .flat_map(|stream| {
                native_types(reader, stream)
                    .filter_map(move |media| Some((stream, PcmFormat::read(&media).ok()?, media)))
            })
            .collect();
        Self { video, audio }
    }

    fn capabilities(&self) -> Capabilities {
        let mut modes = Vec::new();
        let mut ranked: Vec<_> = self.video.iter().collect();
        ranked.sort_by_cached_key(|(_, media)| transfer_rank(transfer_tag(media), None));
        for &(mode, _) in ranked {
            if !modes.contains(&mode) {
                modes.push(mode);
            }
        }
        Capabilities { modes, embedded_audio: !self.audio.is_empty() }
    }
}

fn native_types(reader: &IMFSourceReader, stream: u32) -> impl Iterator<Item = IMFMediaType> + '_ {
    (0..).map_while(move |index| unsafe { reader.GetNativeMediaType(stream, index).ok() })
}

impl Input {
    pub fn capabilities(&self) -> Result<Capabilities> {
        let active = ActiveSource::open(self)?;
        let reader = unsafe { MFCreateSourceReaderFromMediaSource(&active.source, &reader_config(None, false)?)? };
        Ok(NativeTypes::read(&reader, &active.source).capabilities())
    }
}

fn reader_config(callback: Option<&IMFSourceReaderCallback>, low_latency: bool) -> Result<IMFAttributes> {
    unsafe {
        let mut config = None;
        MFCreateAttributes(&mut config, 4)?;
        let config = config.unwrap();
        if let Some(callback) = callback {
            config.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, callback)?;
        }
        config.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
        config.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)?;
        if low_latency {
            config.SetUINT32(&MF_LOW_LATENCY, 1)?;
        }
        Ok(config)
    }
}

#[derive(Clone, Copy, Debug)]
struct NativeVideo {
    format: VideoFormat,
    stride: i32,
    color: ColorInfo,
}

fn transfer_function(value: u32) -> Transfer {
    if value == MFVideoTransFunc_2084.0 as u32 {
        Transfer::Pq
    } else if value == MFVideoTransFunc_HLG.0 as u32 {
        Transfer::Hlg
    } else {
        Transfer::Sdr
    }
}

impl NativeVideo {
    fn with_attributes(mut self, attrs: &IMFAttributes, forced: Option<Transfer>) -> Result<Self> {
        let get = |key: &GUID| unsafe { attrs.GetUINT32(key).ok() };
        if let Some(value) = get(&MF_MT_TRANSFER_FUNCTION).filter(|&v| v != 0) {
            self.format.transfer = transfer_function(value);
        }
        if let Some(range) = get(&MF_MT_VIDEO_NOMINAL_RANGE).filter(|&v| v != 0) {
            self.format.full_range = range == MFNominalRange_0_255.0 as u32;
        }
        if matches!(
            self.format.pixel,
            PixelFormat::Nv12 | PixelFormat::Yuy2 | PixelFormat::Uyvy | PixelFormat::P010 | PixelFormat::Y210
        ) {
            self.color.matrix = get(&MF_MT_YUV_MATRIX).filter(|&v| v != 0).unwrap_or(self.color.matrix);
            self.color.primaries = get(&MF_MT_VIDEO_PRIMARIES).filter(|&v| v != 0).unwrap_or(self.color.primaries);
        }
        if !self.format.pixel.ten_bit() {
            if self.format.is_hdr() {
                return Err(Error::from_hresult(MF_E_INVALIDMEDIATYPE));
            }
            return Ok(self);
        }
        if let Some(siting) = get(&MF_MT_VIDEO_CHROMA_SITING) {
            self.color.chroma_location = match siting & 7 {
                1 => 2, // MPEG-1 centered
                5 => 1, // MPEG-2 left
                7 => 3, // cosited top-left
                _ => self.color.chroma_location,
            };
        }
        self.color.max_cll = get(&MF_MT_MAX_LUMINANCE_LEVEL).unwrap_or(self.color.max_cll);
        self.color.mastering_peak = get(&MF_MT_MAX_MASTERING_LUMINANCE).unwrap_or(self.color.mastering_peak);
        // A manual PQ/HLG selection also overrides stale BT.709 labels. Unspecified
        // primaries and matrix stay unspecified until the final per-sample decision.
        if let Some(transfer) = forced {
            self.format.transfer = transfer;
            if transfer == Transfer::Sdr {
                self.color = ColorInfo { chroma_location: self.color.chroma_location, ..Default::default() };
            } else {
                self.color.primaries = MFVideoPrimaries_BT2020.0 as u32;
                self.color.matrix = MFVideoTransferMatrix_BT2020_10.0 as u32;
            }
        }
        Ok(self)
    }

    fn sample(self, attrs: &IMFAttributes, forced: Option<Transfer>) -> Result<Self> {
        let mut current = self.with_attributes(attrs, forced)?;
        if current.format.is_hdr() {
            if current.color.matrix == 0 {
                current.color.matrix = MFVideoTransferMatrix_BT2020_10.0 as u32;
            }
            if current.color.primaries == 0 {
                current.color.primaries = MFVideoPrimaries_BT2020.0 as u32;
            }
        }
        Ok(current)
    }

    fn pixels(self, sample: &IMFSample, pool: &BufferPool, previous: Option<&Arc<Pixels>>) -> Result<Arc<Pixels>> {
        with_sample_data(sample, self.format, self.stride, |data, first, pitch, row| {
            // Compare all planes before reusing a capture buffer. Padded and inverted
            // samples still go through the checked row copy.
            let size = self.format.byte_len();
            if pitch > 0
                && pitch as usize == row
                && let Some(prior) = previous.filter(|p| p.color == self.color)
                && data.get(first..).and_then(|data| data.get(..size)) == Some(prior.bytes.as_slice())
            {
                return Some(prior.clone());
            }
            let mut pixels = pool.buffer(size);
            pixels.color = self.color;
            copy_rows(data, first, pitch, row, &mut pixels.bytes).then(|| Arc::new(pixels))
        })
    }
}

fn media_format(media: &IMFMediaType) -> Result<NativeVideo> {
    unsafe {
        let subtype = media.GetGUID(&MF_MT_SUBTYPE)?;
        let invalid = || Error::from_hresult(MF_E_INVALIDMEDIATYPE);
        let pixel = [
            MFVideoFormat_NV12,
            MFVideoFormat_YUY2,
            MFVideoFormat_UYVY,
            MFVideoFormat_RGB24,
            MFVideoFormat_RGB32,
            MFVideoFormat_ARGB32,
            MFVideoFormat_P010,
            MFVideoFormat_Y210,
        ]
        .iter()
        .position(|value| *value == subtype)
        .map(|index| PixelFormat::ALL[index])
        .ok_or_else(invalid)?;
        let size = media.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let native_rate = media.GetUINT64(&MF_MT_FRAME_RATE)?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        let rate = Rate::ratio((native_rate >> 32) as u32, native_rate as u32).ok_or_else(invalid)?;
        let interlace = media.GetUINT32(&MF_MT_INTERLACE_MODE).unwrap_or(0);
        if !(2..=4096).contains(&width)
            || !(2..=2160).contains(&height)
            || (matches!(
                pixel,
                PixelFormat::Nv12 | PixelFormat::P010 | PixelFormat::Yuy2 | PixelFormat::Uyvy | PixelFormat::Y210
            ) && width % 2 != 0)
            || (matches!(pixel, PixelFormat::Nv12 | PixelFormat::P010) && height % 2 != 0)
            || (interlace != 0 && interlace != MFVideoInterlace_Progressive.0 as u32)
        {
            return Err(invalid());
        }
        let stride = media.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|stride| stride as i32).unwrap_or_else(|_| {
            if pixel.ten_bit() {
                return (width as usize * pixel.bytes_per_pixel()) as i32;
            }
            MFGetStrideForBitmapInfoHeader(subtype.data1, width)
                .unwrap_or((width as usize * pixel.bytes_per_pixel()) as i32)
        });
        if pixel.ten_bit() && stride < (width as usize * pixel.bytes_per_pixel()) as i32 {
            return Err(invalid());
        }
        NativeVideo {
            format: VideoFormat { width, height, rate, pixel, full_range: false, transfer: Transfer::Sdr },
            stride,
            color: ColorInfo::default(),
        }
        .with_attributes(media, None)
    }
}

fn transfer_tag(attrs: &IMFAttributes) -> Option<Transfer> {
    unsafe { attrs.GetUINT32(&MF_MT_TRANSFER_FUNCTION) }.ok().filter(|&v| v != 0).map(transfer_function)
}

// Compare nominal cadence only for ranking. Keep the negotiated ratio intact
// for MF, timestamps and frame pacing, including 60000/1001 and 1199/20.
pub(crate) fn same_cadence(a: Rate, b: Rate) -> bool {
    a.fps().round() == b.fps().round()
}

fn transfer_rank(tag: Option<Transfer>, forced: Option<Transfer>) -> u8 {
    if tag == Some(forced.unwrap_or(Transfer::Sdr)) {
        0
    } else if tag.is_none() {
        1
    } else {
        2
    }
}

type Candidate = (CaptureMode, Option<Transfer>);

#[derive(Clone, Default)]
pub(crate) struct Attempts {
    failed: Vec<Candidate>,
    hdr: Vec<Candidate>,
    retries: u8,
    started: Option<Instant>,
}

impl Attempts {
    fn rank(&self, candidate: Candidate) -> u8 {
        if self.hdr.contains(&candidate) { 2 } else { transfer_rank(candidate.1, None) }
    }

    fn priority(
        &self,
        candidate: Candidate,
        available: &[Candidate],
        timing: Option<CaptureMode>,
    ) -> (bool, bool, usize, u8, bool, u8) {
        let mode = candidate.0;
        let peer = |m: CaptureMode| (m.width, m.height) == (mode.width, mode.height) && same_cadence(m.rate, mode.rate);
        let rank = self.rank(candidate);
        // A missing SDR tag must not let a heavier format beat NV12. Keep
        // HDR as a fallback and never trade away the current signal timing
        // just to obtain a smaller buffer at another resolution or cadence.
        let hdr = rank == 2;
        let group = available.iter().position(|&c| peer(c.0) && (self.rank(c) == 2) == hdr).unwrap_or(usize::MAX);
        (
            hdr,
            timing.is_some_and(|m| !peer(m)),
            group,
            mode.pixel.capture_priority(),
            !mode.rate.num.is_multiple_of(mode.rate.den),
            rank,
        )
    }

    fn retry(&self, mode: Candidate, auto: bool, hdr: bool, now: Instant) -> Option<Self> {
        let mut next = self.clone();
        let start = *next.started.get_or_insert(now);
        if (!hdr && now.duration_since(start) > Duration::from_secs(8)) || next.retries >= 6 {
            return None;
        }
        if !auto && (hdr || next.retries >= 2) {
            return None;
        }
        if hdr {
            next.hdr.push(mode);
        } else if auto && next.retries > 0 {
            next.failed.push(mode);
        }
        next.retries += 1;
        Some(next)
    }
}

struct Selection {
    video: NativeVideo,
    candidate: Candidate,
    check_hdr: bool,
    tagged: bool,
}

fn select_native(
    reader: &IMFSourceReader,
    mut modes: Vec<(CaptureMode, IMFMediaType)>,
    settings: &CaptureSettings,
    attempts: &Attempts,
) -> Result<Selection> {
    let auto = settings.mode.pixel.is_none();
    modes.retain(|(mode, media)| {
        settings.mode.accepts(*mode) && !attempts.failed.contains(&(*mode, transfer_tag(media)))
    });
    if auto || settings.mode.rate.is_none() || settings.mode.resolution.is_none() {
        let timing = unsafe { reader.GetCurrentMediaType(VIDEO_STREAM) }
            .ok()
            .and_then(|m| media_format(&m).ok())
            .map(|v| CaptureMode::from(v.format));
        // A manually selected format keeps its native transfer metadata.
        let candidate =
            |(mode, media): &(CaptureMode, IMFMediaType)| (*mode, if auto { transfer_tag(media) } else { None });
        let available: Vec<_> = modes.iter().map(candidate).collect();
        modes.sort_by_cached_key(|m| attempts.priority(candidate(m), &available, timing));
    }
    if let Some(transfer) = settings.transfer {
        modes.sort_by_cached_key(|(_, media)| transfer_rank(transfer_tag(media), Some(transfer)));
    }
    let mut deferred = Vec::new();
    for (i, (mode, media)) in modes.iter().enumerate() {
        let candidate = (*mode, transfer_tag(media));
        if unsafe { reader.SetCurrentMediaType(VIDEO_STREAM, None, media) }.is_err() {
            continue;
        }
        let Ok(current) = (unsafe { reader.GetCurrentMediaType(VIDEO_STREAM) }) else { continue };
        let Ok(mut video) = media_format(&current) else { continue };
        if CaptureMode::from(video.format) != *mode {
            continue;
        }
        let tag = transfer_tag(&current).or(candidate.1);
        if let Some(value) = tag {
            video.format.transfer = value;
        }
        // Negotiation sometimes drops the native color tags.
        if let Ok(native) = media_format(media) {
            if video.color.matrix == 0 {
                video.color.matrix = native.color.matrix;
            }
            if video.color.primaries == 0 {
                video.color.primaries = native.color.primaries;
            }
        }
        let check_hdr = auto
            && attempts.retries < 5
            && attempts.rank(candidate) < 2
            && attempts.started.is_none_or(|start| start.elapsed() < Duration::from_secs(8))
            && modes[i + 1..].iter().any(|(m, t)| {
                let other = (*m, transfer_tag(t));
                other != candidate && attempts.rank(other) < 2
            });
        let selection = Selection { video, candidate, check_hdr, tagged: tag.is_some() };
        if check_hdr && video.format.is_hdr() {
            deferred.push((media, selection));
            continue;
        }
        if auto && !deferred.is_empty() && video.format.is_hdr() {
            deferred.push((media, selection));
            break;
        }
        return Ok(selection);
    }
    for (media, mut selection) in deferred {
        if unsafe { reader.SetCurrentMediaType(VIDEO_STREAM, None, media) }.is_ok() {
            selection.check_hdr = false;
            return Ok(selection);
        }
    }
    Err(Error::new(MF_E_INVALIDMEDIATYPE, "The requested native capture mode is unavailable."))
}

#[derive(Clone, Copy)]
pub(crate) struct PcmFormat {
    pub rate: u32,
    channels: usize,
    bytes: usize,
    float: bool,
}

impl PcmFormat {
    pub fn read(media: &IMFMediaType) -> Result<Self> {
        unsafe {
            let subtype = media.GetGUID(&MF_MT_SUBTYPE)?;
            let rate = media.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
            let channels = media.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize;
            let bits = media.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?;
            let float = subtype == MFAudioFormat_Float;
            if (subtype == MFAudioFormat_PCM && matches!(bits, 8 | 16 | 24 | 32) || float && bits == 32)
                && (1..=2).contains(&channels)
                && (8_000..=192_000).contains(&rate)
            {
                Ok(Self { rate, channels, bytes: (bits / 8) as usize, float })
            } else {
                Err(Error::from_hresult(MF_E_INVALIDMEDIATYPE))
            }
        }
    }

    fn sample(self, bytes: &[u8]) -> f32 {
        if self.float {
            return f32::from_le_bytes(bytes[..4].try_into().unwrap());
        }
        match self.bytes {
            1 => (f32::from(bytes[0]) - 128.0) / 128.0,
            2 => f32::from(i16::from_le_bytes(bytes[..2].try_into().unwrap())) / 32768.0,
            3 => i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) as f32 / 2147483648.0,
            4 => i32::from_le_bytes(bytes[..4].try_into().unwrap()) as f32 / 2147483648.0,
            _ => unreachable!(),
        }
    }

    pub fn frames(self, sample: &IMFSample, limit: usize) -> Result<(usize, Vec<[f32; 2]>)> {
        let block_align = self.channels * self.bytes;
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let count = len as usize / block_align;
            let keep = count.min(limit);
            let mut frames = Vec::with_capacity(keep);
            if keep != 0 {
                let data = std::slice::from_raw_parts(data.add((count - keep) * block_align), keep * block_align);
                for frame in data.chunks_exact(block_align) {
                    frames.push([self.sample(frame), self.sample(&frame[block_align - self.bytes..])]);
                }
            }
            buffer.Unlock()?;
            Ok((count, frames))
        }
    }

    fn packet(
        self,
        sample: &IMFSample,
        clock: &mut EmbeddedClock,
        pts: i64,
        arrival: f64,
        video: Option<(i64, f64)>,
    ) -> Result<Packet> {
        let (count, frames) = self.frames(sample, self.rate as usize / 4)?;
        let arrival_start = arrival - count as f64 / f64::from(self.rate);
        let discontinuity = unsafe { sample.GetUINT32(&MFSampleExtension_Discontinuity).unwrap_or(0) != 0 };
        if discontinuity {
            *clock = EmbeddedClock::default();
        }
        let time = clock.packet_time(arrival_start, pts, video) + (count - frames.len()) as f64 / f64::from(self.rate);
        Ok(Packet { time, rate: self.rate, frames, discontinuity })
    }
}

fn select_pcm(reader: &IMFSourceReader, mut types: Vec<(u32, PcmFormat, IMFMediaType)>) -> Option<(u32, PcmFormat)> {
    types.sort_by_key(|(_, format, _)| (format.rate.abs_diff(audio::SAMPLE_RATE), usize::MAX - format.channels));
    for (stream, _, media) in types {
        unsafe {
            if reader.SetStreamSelection(stream, true).is_err() {
                continue;
            }
            if reader.SetCurrentMediaType(stream, None, &media).is_ok()
                && let Ok(format) = reader.GetCurrentMediaType(stream).and_then(|media| PcmFormat::read(&media))
            {
                return Some((stream, format));
            }
            let _ = reader.SetStreamSelection(stream, false);
        }
    }
    None
}

struct Embedded {
    format: PcmFormat,
    sender: SyncSender<Packet>,
    clock: EmbeddedClock,
    sync: Arc<AvSync>,
    status: EmbeddedStatus,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmbeddedStatus {
    Waiting,
    Receiving(Instant),
    Failed,
}

#[derive(Default)]
pub(crate) struct EmbeddedAudioRecovery {
    check: Option<(Instant, Duration)>,
}

impl EmbeddedAudioRecovery {
    pub fn after_wake(&mut self, now: Instant) {
        self.check = Some((now, Duration::from_secs(2)));
    }

    pub fn pending(&self) -> bool {
        self.check.is_some()
    }

    pub fn restart_due(&mut self, status: Option<EmbeddedStatus>, fallback_playing: bool, now: Instant) -> bool {
        if status == Some(EmbeddedStatus::Failed) && !self.pending() {
            self.after_wake(now);
        }
        let Some((since, delay)) = self.check else { return false };
        if fallback_playing || matches!(status, Some(EmbeddedStatus::Receiving(sample)) if sample >= since) {
            self.check = None;
            return false;
        }
        if now - since < delay {
            return false;
        }
        self.check = Some((now, (delay * 2).min(Duration::from_secs(30))));
        true
    }
}

// Observe MF timestamps before the mailbox or any dedup / rendering work.
// A single late callback, PTS reset or skipped sample cannot change a mode.
#[derive(Default)]
struct Timing {
    last: Option<(Instant, i64)>,
    start: Option<(Instant, i64)>,
    count: u32,
    previous: Option<f64>,
    stable: Option<f64>,
}
impl Timing {
    fn observe(&mut self, now: Instant, pts: i64) -> bool {
        let last = self.last.replace((now, pts));
        if last.is_none_or(|(t, p)| {
            pts <= p || pts.saturating_sub(p) > 1_000_000 || now.duration_since(t) > Duration::from_millis(150)
        }) {
            self.start = Some((now, pts));
            self.count = 0;
            self.previous = None;
            let resumed = last.is_some() && self.stable.take().is_some();
            return resumed;
        }
        let (t, p) = self.start.unwrap();
        self.count += 1;
        let elapsed = now.duration_since(t).as_secs_f64();
        if elapsed < 0.25 {
            return false;
        }
        let hz = f64::from(self.count) * 1e7 / (pts - p) as f64;
        let host = f64::from(self.count) / elapsed;
        self.start = Some((now, pts));
        self.count = 0;
        if !(15.0..=300.0).contains(&hz) || (host / hz - 1.).abs() > 0.12 {
            self.previous = None;
            return false;
        }
        let Some(prior) = self.previous.replace(hz) else { return false };
        if (hz / prior - 1.).abs() > 0.015 {
            return false;
        }
        let measured = (hz + prior) * 0.5;
        if self.stable.is_some_and(|old| (measured / old - 1.).abs() < 0.025) {
            return false;
        }
        self.stable = Some(measured);
        true
    }
}
// Match the measured clock to an advertised rational rate. Never use a
// presentation counter (which may include generated or repeated frames).
fn observed_rate(
    f: VideoFormat,
    reported: Rate,
    native: Option<Rate>,
    modes: &[CaptureMode],
    measured: Option<f64>,
) -> Rate {
    let Some(hz) = measured else { return reported };
    let matches = |r: Rate| (r.fps() / hz - 1.).abs() < 0.02;
    if matches(reported) {
        return reported;
    }
    if let Some(r) = native.filter(|r| matches(*r)) {
        return r;
    }
    if let Some(m) = modes
        .iter()
        .filter(|m| (m.width, m.height, m.pixel) == (f.width, f.height, f.pixel) && matches(m.rate))
        .min_by(|a, b| (a.rate.fps() - hz).abs().total_cmp(&(b.rate.fps() - hz).abs()))
    {
        return m.rate;
    }
    // A few drivers cache both media type tables for the lifetime of a reader.
    // Limit inference without corroboration to 60 <-> 120 Hz.
    let common = |n: f64| [60., 120.].iter().any(|v| (*v / n - 1.).abs() < 0.02);
    if common(hz) && common(reported.fps()) {
        [Rate::FPS_60, Rate::FPS_5994, Rate::FPS_120, Rate::FPS_11988]
            .into_iter()
            .min_by(|a, b| (a.fps() - hz).abs().total_cmp(&(b.fps() - hz).abs()))
            .unwrap()
    } else {
        reported
    }
}
struct Survey {
    generation: u64,
    current: NativeVideo,
    native: Option<NativeVideo>,
    modes: Vec<CaptureMode>,
}
struct Reader {
    inner: IMFSourceReader,
}

// An asynchronous source reader is called by the MF work queue and its owner.
unsafe impl Send for Reader {}

#[implement(IMFSourceReaderCallback)]
struct SourceCallback {
    state: Arc<State>,
}

struct State {
    feed: Arc<Feed>,
    reader: Mutex<Option<Reader>>,
    media: Mutex<Option<NativeVideo>>,
    transfer: Option<Transfer>,
    sequence: AtomicU64,
    startup_failure: OnceLock<Instant>,
    selection: OnceLock<Selection>,
    first_transfer: OnceLock<Option<Transfer>>,
    pool: BufferPool,
    previous_pixels: Mutex<Option<Arc<Pixels>>>,
    audio_stream: OnceLock<u32>,
    audio: Mutex<Option<Embedded>>,
    video_clock: Mutex<Option<(i64, f64)>>,
    timing: Mutex<Timing>,
    generation: AtomicU64,
    failed: std::sync::atomic::AtomicBool,
}

impl State {
    fn reader(&self) -> Option<IMFSourceReader> {
        self.reader.lock().unwrap().as_ref().map(|reader| reader.inner.clone())
    }

    fn audio_failed(&self, error: impl Into<String>) {
        if let Some(audio) = self.audio.lock().unwrap().as_mut() {
            audio.status = EmbeddedStatus::Failed;
            audio.sync.error(error);
        }
    }

    fn read_audio(
        &self,
        reader: &IMFSourceReader,
        stream: u32,
        status: HRESULT,
        flags: u32,
        pts: i64,
        sample: Ref<IMFSample>,
    ) {
        let arrival = audio::host_time();
        if status.is_err() || flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
            self.audio_failed(format!("Embedded audio capture stopped ({status:?})."));
            return;
        }
        let result = (|| -> Result<bool> {
            let mut state = self.audio.lock().unwrap();
            let Some(audio) = state.as_mut() else { return Ok(false) };
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                let media = unsafe { reader.GetCurrentMediaType(stream)? };
                audio.format = PcmFormat::read(&media)?;
                audio.clock = EmbeddedClock::default();
            }
            if let Some(sample) = sample.as_ref() {
                let video = *self.video_clock.lock().unwrap();
                let stable = audio.clock.stable();
                let packet = audio.format.packet(sample, &mut audio.clock, pts, arrival, video)?;
                if let Ok(mut report) = audio.sync.report.try_lock() {
                    report.estimated_clock |= stable && !audio.clock.stable();
                    report.embedded_clock_locked = Some(audio.clock.stable());
                    report.embedded_correction_ms = Some(audio.clock.correction_ms());
                }
                if !packet.frames.is_empty() {
                    audio.status = EmbeddedStatus::Receiving(Instant::now());
                }
                if let Err(std::sync::mpsc::TrySendError::Full(_)) = audio.sender.try_send(packet) {
                    audio.sync.report.lock().unwrap().dropped_packets += 1;
                }
            }
            Ok(true)
        })();
        let result =
            result.and_then(|active| if active && self.reader().is_some() { request(reader, stream) } else { Ok(()) });
        if let Err(error) = result {
            self.audio_failed(format!("Embedded audio capture failed ({error})."));
        }
    }
}

fn request(reader: &IMFSourceReader, stream: u32) -> Result<()> {
    unsafe { reader.ReadSample(stream, 0, None, None, None, None) }
}

impl IMFSourceReaderCallback_Impl for SourceCallback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        stream: u32,
        flags: u32,
        timestamp: i64,
        sample: Ref<IMFSample>,
    ) -> Result<()> {
        let arrival = Instant::now();
        let Some(reader) = self.state.reader() else { return Ok(()) };
        if self.state.audio_stream.get() == Some(&stream) {
            self.state.read_audio(&reader, stream, status, flags, timestamp, sample);
            return Ok(());
        }
        if status.is_err() || flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            // The source reader is unusable after this error. Reopen it on
            // the owner thread, never from the MF callback while it is active.
            self.state.failed.store(true, Ordering::Release);
            if status == MF_E_HW_MFT_FAILED_START_STREAMING && self.state.sequence.load(Ordering::Relaxed) == 0 {
                let _ = self.state.startup_failure.set(arrival);
            }
            self.state.feed.signal(Signal::Error, format!("Capture failed ({status:?})."));
            return Ok(());
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            self.state.failed.store(true, Ordering::Release);
            self.state.feed.signal(Signal::Lost, String::new());
            return Ok(());
        }
        if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32
            != 0
        {
            let format = unsafe { reader.GetCurrentMediaType(VIDEO_STREAM) }.and_then(|media| media_format(&media));
            match format {
                Ok(format) => {
                    *self.state.media.lock().unwrap() = Some(format);
                    *self.state.timing.lock().unwrap() = Timing::default();
                    self.state.generation.fetch_add(1, Ordering::Release);
                }
                Err(error) => {
                    self.state.failed.store(true, Ordering::Release);
                    self.state.feed.signal(Signal::Error, error.to_string());
                    return Ok(());
                }
            }
        }
        if self.state.failed.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some(sample) = sample.as_ref() {
            if self.state.audio_stream.get().is_some() {
                *self.state.video_clock.lock().unwrap() = Some((timestamp, audio::host_time()));
            }
            if self.state.timing.lock().unwrap().observe(arrival, timestamp) {
                self.state.generation.fetch_add(1, Ordering::Release);
            }
            let native = self.state.media.lock().unwrap().unwrap();
            let video = match native.sample(sample, self.state.transfer) {
                Ok(current) => current,
                Err(error) => {
                    self.state.failed.store(true, Ordering::Release);
                    self.state.feed.signal(Signal::Error, error.to_string());
                    return Ok(());
                }
            };
            let selection = self.state.selection.get().unwrap();
            let reuse = self.state.feed.dedup_mode(video.format.rate) != crate::settings::DedupMode::Off;
            let previous = self.state.previous_pixels.lock().unwrap().take();
            let reference = previous.as_ref().filter(|_| reuse);
            match video.pixels(sample, &self.state.pool, reference) {
                Ok(pixels) => {
                    let sequence = self.state.sequence.fetch_add(1, Ordering::Relaxed);
                    if sequence == 0 {
                        let tag = transfer_tag(sample).or_else(|| selection.tagged.then_some(video.format.transfer));
                        let _ = self.state.first_transfer.set(tag);
                        if video.format.is_hdr() && selection.check_hdr {
                            let _ = self.state.startup_failure.set(arrival);
                            return Ok(());
                        }
                    }
                    if let Some(trace) = &self.state.feed.trace
                        && reference.is_some_and(|p| Arc::ptr_eq(p, &pixels))
                    {
                        trace.record("capture_reused", audio::qpc_now(), sequence, None, 0);
                    }
                    if reuse {
                        *self.state.previous_pixels.lock().unwrap() = Some(pixels.clone());
                    }
                    self.state.feed.push(CaptureFrame {
                        file_release: None,
                        format: video.format,
                        sequence,
                        pixels,
                        arrival,
                        pts: Duration::from_nanos(timestamp.max(0) as u64 * 100),
                        copy_time: arrival.elapsed(),
                    });
                }
                Err(error) => {
                    self.state.generation.fetch_add(1, Ordering::Release);
                    self.state.feed.signal(Signal::Lost, error.to_string());
                }
            }
        }
        if self.state.reader().is_some()
            && let Err(error) = request(&reader, VIDEO_STREAM)
        {
            self.state.failed.store(true, Ordering::Release);
            self.state.feed.signal(Signal::Error, error.to_string());
        }
        Ok(())
    }

    fn OnFlush(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> Result<()> {
        Ok(())
    }
}

fn copy_rows(data: &[u8], first: usize, pitch: i32, bytes: usize, destination: &mut [u8]) -> bool {
    if bytes == 0 || destination.is_empty() || !destination.len().is_multiple_of(bytes) {
        return false;
    }
    let rows = destination.len() / bytes;
    let stride = pitch.unsigned_abs() as usize;
    if stride < bytes {
        return false;
    }
    let Some(span) = (rows - 1).checked_mul(stride) else { return false };
    let start = if pitch < 0 { first.checked_sub(span) } else { Some(first) };
    let Some(start) = start else { return false };
    let Some(end) = first.max(start.saturating_add(span)).checked_add(bytes) else { return false };
    if end > data.len() {
        return false;
    }
    if pitch > 0 && stride == bytes {
        destination.copy_from_slice(&data[start..end]);
    } else {
        for (row, output) in destination.chunks_exact_mut(bytes).enumerate() {
            let offset = if pitch < 0 { first - row * stride } else { first + row * stride };
            output.copy_from_slice(&data[offset..offset + bytes]);
        }
    }
    true
}

#[cfg(test)]
fn read_sample(sample: &IMFSample, format: VideoFormat, stride: i32, destination: &mut [u8]) -> Result<()> {
    if destination.len() != format.byte_len() {
        return Err(Error::from_hresult(MF_E_INVALIDMEDIATYPE));
    }
    with_sample_data(sample, format, stride, |data, first, pitch, row| {
        copy_rows(data, first, pitch, row, destination).then_some(())
    })
}

fn with_sample_data<T>(
    sample: &IMFSample,
    format: VideoFormat,
    stride: i32,
    read: impl FnOnce(&[u8], usize, i32, usize) -> Option<T>,
) -> Result<T> {
    unsafe {
        if format.byte_len() == 0 {
            return Err(Error::from_hresult(MF_E_INVALIDMEDIATYPE));
        }
        let buffer = if sample.GetBufferCount()? == 1 {
            sample.GetBufferByIndex(0)?
        } else {
            sample.ConvertToContiguousBuffer()?
        };
        let row_bytes = format.width as usize * format.pixel.bytes_per_pixel();
        let rows = format.byte_len() / row_bytes;
        let invalid = || Error::new(MF_E_INVALIDMEDIATYPE, "Invalid video buffer layout.");
        if let Ok(layout) = buffer.cast::<IMF2DBuffer2>() {
            let (mut start, mut base, mut pitch, mut length) = (ptr::null_mut(), ptr::null_mut(), 0, 0);
            layout.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut start, &mut pitch, &mut base, &mut length)?;
            let value = if !base.is_null() && (!format.pixel.ten_bit() || pitch > 0) {
                (start as usize)
                    .checked_sub(base as usize)
                    .and_then(|first| read(std::slice::from_raw_parts(base, length as usize), first, pitch, row_bytes))
            } else {
                None
            };
            layout.Unlock2D()?;
            return value.ok_or_else(invalid);
        }
        let (mut start, mut length) = (ptr::null_mut(), 0);
        buffer.Lock(&mut start, None, Some(&mut length))?;
        // Lock() may return a tightly packed copy even for a padded media type.
        let stride =
            if format.pixel.ten_bit() && length as usize == format.byte_len() { row_bytes as i32 } else { stride };
        let first = if stride < 0 { (rows - 1) * stride.unsigned_abs() as usize } else { 0 };
        let value = (!start.is_null())
            .then(|| read(std::slice::from_raw_parts(start, length as usize), first, stride, row_bytes))
            .flatten();
        buffer.Unlock()?;
        value.ok_or_else(invalid)
    }
}

struct ActiveSource {
    activation: IMFActivate,
    source: IMFMediaSource,
}

impl ActiveSource {
    fn open(input: &Input) -> Result<Self> {
        let source = unsafe { input.activation.ActivateObject()? };
        Ok(Self { activation: input.activation.clone(), source })
    }
}

impl Drop for ActiveSource {
    fn drop(&mut self) {
        unsafe {
            let _ = self.activation.ShutdownObject();
        }
    }
}

pub(crate) struct Capture {
    state: Arc<State>,
    _source: ActiveSource,
    pub capabilities: Capabilities,
    survey: Option<std::thread::JoinHandle<Option<Survey>>>,
    next_survey: Instant,
    last_generation: u64,
    pub rate_fallback: bool,
    switched: Rate,
    pub rechecked: Option<Rate>,
    attempts: Attempts,
    pub auto: bool,
}

impl Capture {
    // Poll native types on an MTA worker, never open another ActivateObject on
    // the same IMFActivate (its shutdown would tear down the live session).
    pub fn refresh(&mut self, now: Instant, settings: &CaptureSettings) -> (bool, bool) {
        let state = &self.state;
        if state.failed.load(Ordering::Acquire) {
            return (false, true);
        }
        let generation = state.generation.load(Ordering::Acquire);
        if let Some(job) = &self.survey {
            if !job.is_finished() {
                return (false, false);
            }
            let Some(s) = self.survey.take().unwrap().join().ok().flatten() else { return (false, false) };
            if s.generation != generation {
                return (false, false);
            }
            // Some drivers reject live enumeration during a mode change.
            // Keep the last complete list and still process the sample clock.
            let mut changed = !s.modes.is_empty() && s.modes != self.capabilities.modes;
            if changed {
                self.capabilities.modes = s.modes;
            }
            let mut reopen = false;
            let mut media = state.media.lock().unwrap();
            let current = media.as_mut().unwrap();
            let f = current.format;
            let measured = state.timing.lock().unwrap().stable;
            let mut next = s.current;
            // Keep negotiated colour tags when the reader omits them on polling.
            if (f.width, f.height, f.pixel) == (next.format.width, next.format.height, next.format.pixel) {
                let rate = observed_rate(
                    f,
                    next.format.rate,
                    s.native.map(|v| v.format.rate),
                    &self.capabilities.modes,
                    measured,
                );
                next = *current;
                next.format.rate = rate;
            }
            if f != next.format {
                changed = true;
                *current = next;
                *state.previous_pixels.lock().unwrap() = None;
            }
            let mode = CaptureMode::from(next.format);
            // Compare against the last survey, since the callback may have
            // replaced state.media already. Retain the latch across a reopen.
            let stale_high = !same_cadence(self.switched, mode.rate)
                && self.switched.fps() > mode.rate.fps()
                && self
                    .capabilities
                    .modes
                    .iter()
                    .any(|m| m.rate == self.switched && (m.width, m.height) == (mode.width, mode.height));
            if (stale_high || !self.capabilities.modes.contains(&mode)) && self.rechecked != Some(mode.rate) {
                reopen = true;
                self.rechecked = Some(mode.rate);
            } else if measured.is_some() && self.rechecked != Some(mode.rate) {
                self.rechecked = None;
            }
            self.switched = mode.rate;
            let fallback =
                settings.mode.rate.is_some() && !self.capabilities.modes.iter().any(|&m| settings.mode.accepts(m));
            if self.rate_fallback != fallback {
                self.rate_fallback = fallback;
                changed = true;
                reopen |= !fallback && !settings.mode.accepts(mode);
            }
            return (changed, reopen);
        }
        if now < self.next_survey && self.last_generation == generation {
            return (false, false);
        }
        self.last_generation = generation;
        self.next_survey = now + Duration::from_millis(800);
        let shared = state.clone();
        self.survey = std::thread::Builder::new()
            .name("capture-modes".into())
            .spawn(move || unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
                let result = (|| {
                    let reader = shared.reader()?;
                    let read = |m: Result<IMFMediaType>| m.and_then(|m| media_format(&m)).ok();
                    let current =
                        read(reader.GetCurrentMediaType(VIDEO_STREAM)).or_else(|| *shared.media.lock().unwrap())?;
                    let native =
                        read(reader.GetNativeMediaType(VIDEO_STREAM, MF_SOURCE_READER_CURRENT_TYPE_INDEX.0 as u32));
                    let mut video = Vec::new();
                    for i in 0..4096 {
                        if shared.failed.load(Ordering::Acquire) {
                            return None;
                        }
                        match reader.GetNativeMediaType(VIDEO_STREAM, i) {
                            Ok(m) => {
                                if let Ok(v) = media_format(&m) {
                                    video.push((v.format.into(), m))
                                }
                            }
                            Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
                            Err(_) => {
                                video.clear();
                                break;
                            }
                        }
                    }
                    let modes = NativeTypes { video, audio: vec![] }.capabilities().modes;
                    Some(Survey { generation, current, native, modes })
                })();
                CoUninitialize();
                result
            })
            .ok();
        (false, false)
    }

    pub fn embedded_audio(&self) -> Option<EmbeddedStatus> {
        self.state.audio.lock().unwrap().as_ref().map(|audio| audio.status)
    }

    pub fn startup_retry(&self) -> Option<(Instant, Attempts)> {
        let failed = *self.state.startup_failure.get()?;
        let candidate = self.state.selection.get()?.candidate;
        let hdr = self.state.first_transfer.get().is_some();
        let delay = if hdr {
            0
        } else if self.attempts.retries == 0 {
            300
        } else {
            750
        };
        let next = self.attempts.retry(candidate, self.auto, hdr, failed)?;
        Some((failed + Duration::from_millis(delay), next))
    }

    #[cfg(test)]
    pub fn start(
        input: &Input,
        feed: Arc<Feed>,
        settings: &CaptureSettings,
        sync: Option<&Arc<AvSync>>,
    ) -> Result<(Self, Option<audio::Source>)> {
        Self::attempt(input, feed, settings, sync, Attempts::default())
    }

    pub fn attempt(
        input: &Input,
        feed: Arc<Feed>,
        settings: &CaptureSettings,
        sync: Option<&Arc<AvSync>>,
        attempts: Attempts,
    ) -> Result<(Self, Option<audio::Source>)> {
        unsafe {
            let active = ActiveSource::open(input)?;
            let state = Arc::new(State {
                feed,
                reader: Mutex::new(None),
                media: Mutex::new(None),
                transfer: settings.mode.pixel.filter(|p| p.ten_bit()).and(settings.transfer),
                selection: OnceLock::new(),
                first_transfer: OnceLock::new(),
                sequence: AtomicU64::new(0),
                startup_failure: OnceLock::new(),
                pool: BufferPool::default(),
                previous_pixels: Mutex::new(None),
                audio_stream: OnceLock::new(),
                audio: Mutex::new(None),
                video_clock: Mutex::new(None),
                timing: Mutex::default(),
                generation: AtomicU64::new(0),
                failed: Default::default(),
            });
            let callback: IMFSourceReaderCallback = SourceCallback { state: state.clone() }.into();
            let low_latency = std::env::var_os("HALCYON_MF_LOW_LATENCY").is_some_and(|value| value == "1");
            let reader =
                MFCreateSourceReaderFromMediaSource(&active.source, &reader_config(Some(&callback), low_latency)?)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO_STREAM, true)?;
            let types = NativeTypes::read(&reader, &active.source);
            let capabilities = types.capabilities();
            let mut effective = settings.clone();
            let rate_fallback =
                settings.mode.rate.is_some() && !capabilities.modes.iter().any(|&m| settings.mode.accepts(m));
            if rate_fallback {
                effective.mode.rate = None
            }
            let selected = select_native(&reader, types.video, &effective, &attempts)?;
            let capture = Self {
                state,
                _source: active,
                capabilities,
                attempts,
                auto: settings.mode.pixel.is_none(),
                survey: None,
                next_survey: Instant::now() + Duration::from_millis(800),
                last_generation: 0,
                rate_fallback,
                switched: selected.video.format.rate,
                rechecked: None,
            };
            *capture.state.media.lock().unwrap() = Some(selected.video);
            let _ = capture.state.selection.set(selected);
            *capture.state.reader.lock().unwrap() = Some(Reader { inner: reader.clone() });
            let mut embedded = None;
            if matches!(settings.audio, AudioChoice::Auto | AudioChoice::Embedded)
                && let Some(sync) = sync
                && let Some((stream, format)) = select_pcm(&reader, types.audio)
            {
                let (sender, receiver) = audio::pcm_channel();
                capture.state.audio_stream.get_or_init(|| stream);
                *capture.state.audio.lock().unwrap() = Some(Embedded {
                    format,
                    sender,
                    clock: EmbeddedClock::default(),
                    sync: sync.clone(),
                    status: EmbeddedStatus::Waiting,
                });
                embedded = Some(receiver);
            }
            request(&reader, VIDEO_STREAM)?;
            if let Some(&stream) = capture.state.audio_stream.get()
                && request(&reader, stream).is_err()
            {
                let _ = reader.SetStreamSelection(stream, false);
                capture.state.audio.lock().unwrap().take();
                embedded = None;
            }
            let audio = match (&settings.audio, embedded) {
                (_, Some(receiver)) => Some(audio::Source::Embedded(receiver)),
                (AudioChoice::Auto, None) => {
                    Some(audio::Source::Auto { video_id: input.id.clone(), video_name: input.name.clone() })
                }
                (AudioChoice::Endpoint(id), None) => Some(audio::Source::Endpoint(id.clone())),
                _ => None,
            };
            Ok((capture, audio))
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.state.failed.store(true, Ordering::Release);
        if let Some(job) = self.survey.take() {
            let _ = job.join();
        }
        let reader = self.state.reader.lock().unwrap().take();
        self.state.audio.lock().unwrap().take();
        unsafe {
            if let Some(reader) = reader {
                let _ = reader.inner.Flush(MF_SOURCE_READER_ALL_STREAMS.0 as u32);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_reader_follows_raw_clock_but_keeps_reported_fractional_rates() {
        let f = VideoFormat {
            width: 1920,
            height: 1080,
            pixel: PixelFormat::Nv12,
            rate: Rate::FPS_60,
            transfer: Transfer::Sdr,
            full_range: false,
        };
        let modes = [CaptureMode::from(f)];
        assert_eq!(observed_rate(f, f.rate, None, &modes, Some(120.)), Rate::FPS_120);
        assert_eq!(observed_rate(f, f.rate, None, &modes, Some(119.88)), Rate::FPS_11988);
        assert_eq!(observed_rate(f, Rate::FPS_120, None, &modes, Some(60.)), Rate::FPS_60);
        assert_eq!(observed_rate(f, Rate::FPS_5994, None, &modes, Some(60.)), Rate::FPS_5994);
        assert_eq!(observed_rate(f, f.rate, None, &modes, Some(42.)), f.rate);
    }
    #[test]
    fn input_clock_detects_rate_changes_without_counting_display_fps() {
        let mut clock = Timing::default();
        let mut now = Instant::now();
        let mut pts = 0;
        for rate in [Rate::FPS_60, Rate::FPS_120, Rate::FPS_5994, Rate::FPS_11988] {
            for i in 0..rate.fps().round() as u64 {
                now += rate.period();
                pts += (rate.period().as_nanos() / 100) as i64;
                if i != 3 {
                    clock.observe(now, pts);
                }
            }
            assert!((clock.stable.unwrap() - rate.fps()).abs() < 0.05);
        }
    }
    #[test]
    fn embedded_audio_reopens_only_after_a_failure_or_a_stalled_wake() {
        let now = Instant::now();
        let second = Duration::from_secs(1);
        let old_packet = Some(EmbeddedStatus::Receiving(now));
        let mut recovery = EmbeddedAudioRecovery::default();
        assert!(!recovery.restart_due(old_packet, false, now + second));
        recovery.after_wake(now + second);
        assert!(!recovery.restart_due(old_packet, false, now + 2 * second));
        assert!(recovery.restart_due(old_packet, false, now + 3 * second));
        assert!(!recovery.restart_due(None, false, now + 6 * second));
        assert!(recovery.restart_due(None, false, now + 7 * second));
        let fresh_packet = Some(EmbeddedStatus::Receiving(now + 8 * second));
        assert!(!recovery.restart_due(fresh_packet, false, now + 8 * second));
        assert!(!recovery.pending());
        assert!(!recovery.restart_due(Some(EmbeddedStatus::Failed), false, now + 9 * second));
        assert!(recovery.restart_due(Some(EmbeddedStatus::Failed), false, now + 11 * second));
        assert!(!recovery.restart_due(None, true, now + 12 * second));
        assert!(!recovery.pending());
    }

    // Set HALCYON_CAPTURE_PROBE to a specific device name or id to opt in. Never
    // enumerate samples from another camera and never store any image data.
    #[test]
    fn inspect_native_capture_types() {
        let Ok(name) = std::env::var("HALCYON_CAPTURE_PROBE") else { return };
        let _mf = MediaFoundation::start().unwrap();
        let inputs = inputs().unwrap();
        let input = inputs
            .iter()
            .find(|x| x.name == name || x.id.eq_ignore_ascii_case(&name))
            .expect("Named capture device not found");
        let active = ActiveSource::open(input).unwrap();
        let reader =
            unsafe { MFCreateSourceReaderFromMediaSource(&active.source, &reader_config(None, false).unwrap()) }
                .unwrap();
        let mut count = 0;
        for media in native_types(&reader, VIDEO_STREAM) {
            unsafe {
                let guid = media.GetGUID(&MF_MT_SUBTYPE).unwrap();
                let size = media.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let rate = media.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                let details = [
                    MF_MT_TRANSFER_FUNCTION,
                    MF_MT_VIDEO_PRIMARIES,
                    MF_MT_YUV_MATRIX,
                    MF_MT_VIDEO_NOMINAL_RANGE,
                    MF_MT_DEFAULT_STRIDE,
                    MF_MT_MAX_LUMINANCE_LEVEL,
                    MF_MT_MAX_MASTERING_LUMINANCE,
                ]
                .map(|key| media.GetUINT32(&key).ok());
                println!(
                    "{:08x} {}x{} {}/{} transfer,primaries,matrix,range,stride,cll,master={details:?}",
                    guid.data1,
                    size >> 32,
                    size as u32,
                    rate >> 32,
                    rate as u32
                );
                count += 1;
            }
        }
        assert!(count > 0);
        if std::env::var_os("HALCYON_PROBE_AUTO").is_some() {
            let settings = CaptureSettings { audio: AudioChoice::Off, ..Default::default() };
            let modes = NativeTypes::read(&reader, &active.source).video;
            let selection = select_native(&reader, modes, &settings, &Attempts::default()).unwrap();
            println!("Auto negotiated {:?}", selection.video.format);
            if let Ok(value) = std::env::var("HALCYON_PROBE_MODE") {
                let mode = crate::capture_settings::CaptureRequest::from_ini(&value).unwrap();
                let settings = CaptureSettings { mode, ..settings };
                let modes = NativeTypes::read(&reader, &active.source).video;
                let selected = select_native(&reader, modes, &settings, &Attempts::default()).unwrap();
                assert!(mode.accepts(selected.video.format.into()));
                println!("Requested {value} negotiated {:?}", selected.video.format);
            }
        }
        if std::env::var_os("HALCYON_PROBE_SAMPLES").is_none() {
            return;
        }
        let mode = native_types(&reader, VIDEO_STREAM)
            .filter_map(|media| media_format(&media).ok())
            .map(|media| media.format)
            .filter(|format| format.pixel == PixelFormat::P010)
            .max_by_key(|format| {
                (format.rate == Rate::FPS_5994, format.width * format.height, format.rate.fps() as u32)
            })
            .expect("No P010 mode");
        drop(reader);
        drop(active);
        let settings = CaptureSettings { mode: mode.into(), transfer: None, audio: AudioChoice::Off };
        let feed = Arc::new(Feed::new(None));
        let (capture, _) = Capture::start(input, feed.clone(), &settings, None).unwrap();
        println!("Negotiated: {:?}", capture.state.media.lock().unwrap());
        let started = Instant::now();
        let mut prior: Option<CaptureFrame> = None;
        let mut changes = 0;
        let mut levels = [false; 1024];
        let mut count = 0;
        while count < 120 && started.elapsed() < Duration::from_secs(8) {
            let (sample, _) = feed.take::<()>(None::<fn(&CaptureFrame, u8) -> ((), bool)>);
            assert_ne!(sample.signal, Signal::Error, "{}", sample.detail);
            if let Some(frame) = sample.frame {
                assert_eq!(frame.format.pixel, PixelFormat::P010);
                if count == 0 {
                    println!("First sample: {:?} {:?}", frame.format, frame.pixels.color);
                }
                let bytes = &frame.pixels.bytes;
                for i in (0..frame.format.width as usize * frame.format.height as usize * 2).step_by(1022) {
                    levels[(u16::from_le_bytes([bytes[i], bytes[i + 1]]) >> 6) as usize] = true;
                }
                if prior.as_ref().is_some_and(|last| last.pixels.bytes != *bytes) {
                    changes += 1;
                }
                prior = Some(frame);
                count += 1;
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        println!(
            "P010 samples={count}, adjacent changes={changes}, sampled luma levels={}, time={:?}",
            levels.iter().filter(|&&v| v).count(),
            started.elapsed()
        );
        assert!(count > 0);
    }

    #[test]
    fn integer_capture_prefers_peers_without_retiming_fractional_sources() {
        let mode = |num, den| CaptureMode {
            width: 1920,
            height: 1080,
            rate: Rate::ratio(num, den).unwrap(),
            pixel: PixelFormat::Nv12,
        };
        for (fractional, integer) in [
            (mode(30_000, 1001), mode(30, 1)),
            (mode(60_000, 1001), mode(60, 1)),
            (mode(1199, 20), mode(60, 1)),
            (mode(120_000, 1001), mode(120, 1)),
        ] {
            let mut candidates = [
                (fractional, None),
                (mode(50, 1), None),
                (CaptureMode { width: 1280, ..integer }, None),
                (integer, None),
                (integer, Some(Transfer::Pq)),
            ];
            let available = candidates;
            let attempts = Attempts::default();
            candidates.sort_by_key(|&c| attempts.priority(c, &available, Some(fractional)));
            assert_eq!(candidates[0], (integer, None));
            assert_eq!(candidates[1], (fractional, None));
            assert_eq!(candidates[4].1, Some(Transfer::Pq));
        }
        let mut candidates = [(mode(60_000, 1001), None), (mode(30, 1), None)];
        let available = candidates;
        candidates.sort_by_key(|&c| Attempts::default().priority(c, &available, None));
        assert_eq!(candidates, available);
    }

    #[test]
    fn auto_prefers_nv12_then_native_low_bandwidth_formats_within_the_signal_timing() {
        use PixelFormat::*;
        let base = CaptureMode { width: 3840, height: 2160, rate: Rate::FPS_60, pixel: Nv12 };
        let mut choices: Vec<_> = PixelFormat::ALL
            .into_iter()
            .rev()
            .map(|pixel| (CaptureMode { pixel, ..base }, (pixel != Nv12).then_some(Transfer::Sdr)))
            .collect();
        choices.insert(0, (CaptureMode { width: 1920, height: 1080, ..base }, Some(Transfer::Sdr)));
        choices.push((CaptureMode { pixel: P010, ..base }, Some(Transfer::Pq)));
        let available = choices.clone();
        let attempts = Attempts::default();
        choices.sort_by_key(|&c| attempts.priority(c, &available, Some(base)));
        assert_eq!(
            choices.iter().take(8).map(|c| c.0.pixel).collect::<Vec<_>>(),
            [Nv12, Yuy2, Uyvy, P010, Rgb24, Rgb32, Argb32, Y210]
        );
        assert_eq!(choices[8].0.width, 1920);
        assert_eq!(choices[9].1, Some(Transfer::Pq));
    }

    #[test]
    fn auto_capture_prioritizes_sdr_and_bounds_startup_retries() {
        assert!(transfer_rank(Some(Transfer::Sdr), None) < transfer_rank(None, None));
        for hdr in [Transfer::Pq, Transfer::Hlg] {
            assert!(transfer_rank(None, None) < transfer_rank(Some(hdr), None));
            assert!(transfer_rank(Some(hdr), Some(hdr)) < transfer_rank(Some(Transfer::Sdr), Some(hdr)));
        }
        let mode = CaptureMode { width: 3840, height: 2160, rate: Rate::FPS_60, pixel: PixelFormat::P010 };
        let now = Instant::now();
        let a = Attempts::default().retry((mode, None), true, true, now).unwrap();
        assert_eq!(a.rank((mode, None)), 2);
        assert_eq!(a.rank((mode, Some(Transfer::Sdr))), 0);
        let b = a.retry((mode, Some(Transfer::Sdr)), true, false, now).unwrap();
        assert_eq!(b.failed, [(mode, Some(Transfer::Sdr))]);
        assert!(b.retry((mode, None), true, false, now + Duration::from_secs(10)).is_none());
        assert!(b.retry((mode, None), false, false, now).is_none());
    }

    #[test]
    fn y210_native_mode_accepts_odd_height_but_rejects_partial_pairs_and_short_pitch() {
        let _mf = MediaFoundation::start().unwrap();
        unsafe {
            let media = MFCreateMediaType().unwrap();
            media.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_Y210).unwrap();
            media.SetUINT64(&MF_MT_FRAME_RATE, (120u64 << 32) | 1).unwrap();
            media.SetUINT64(&MF_MT_FRAME_SIZE, (8u64 << 32) | 3).unwrap();
            let native = media_format(&media).unwrap();
            assert_eq!((native.format.pixel, native.stride, native.format.byte_len()), (PixelFormat::Y210, 32, 96));
            let sample = MFCreateSample().unwrap();
            assert_eq!(native.sample(&sample, Some(Transfer::Hlg)).unwrap().format.transfer, Transfer::Hlg);
            media.SetUINT32(&MF_MT_DEFAULT_STRIDE, 40).unwrap();
            assert_eq!(media_format(&media).unwrap().stride, 40);
            media.SetUINT32(&MF_MT_DEFAULT_STRIDE, 16).unwrap();
            assert!(media_format(&media).is_err());
            media.SetUINT32(&MF_MT_DEFAULT_STRIDE, 40).unwrap();
            media.SetUINT64(&MF_MT_FRAME_SIZE, (7u64 << 32) | 3).unwrap();
            assert!(media_format(&media).is_err());
        }
    }

    #[test]
    fn native_p010_tracks_tags_sample_changes_and_manual_color_selection() {
        let _mf = MediaFoundation::start().unwrap();
        unsafe {
            let media = MFCreateMediaType().unwrap();
            media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            media.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_P010).unwrap();
            media.SetUINT64(&MF_MT_FRAME_SIZE, (3840u64 << 32) | 2160).unwrap();
            media.SetUINT64(&MF_MT_FRAME_RATE, (60_000u64 << 32) | 1001).unwrap();
            let plain = media_format(&media).unwrap();
            assert_eq!((plain.format.rate, plain.format.transfer, plain.stride), (Rate::FPS_5994, Transfer::Sdr, 7680));
            let sample = MFCreateSample().unwrap();
            assert!(!plain.sample(&sample, None).unwrap().format.is_hdr());
            media.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_2084.0 as u32).unwrap();
            media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32).unwrap();
            media.SetUINT32(&MF_MT_MAX_LUMINANCE_LEVEL, 1200).unwrap();
            media.SetUINT32(&MF_MT_VIDEO_CHROMA_SITING, 5).unwrap();
            media.SetUINT32(&MF_MT_MAX_MASTERING_LUMINANCE, 1000).unwrap();
            let native = media_format(&media).unwrap();
            let pq = native.sample(&sample, None).unwrap();
            assert_eq!(pq.color.chroma_location, 1);
            for (siting, location) in [(1, 2), (7, 3), (0, 1)] {
                sample.SetUINT32(&MF_MT_VIDEO_CHROMA_SITING, siting).unwrap();
                assert_eq!(native.sample(&sample, None).unwrap().color.chroma_location, location);
            }
            assert_eq!((pq.format.transfer, pq.format.full_range), (Transfer::Pq, true));
            assert_eq!(
                (pq.color.primaries, pq.color.matrix, pq.color.max_cll, pq.color.mastering_peak),
                (9, 4, 1200, 1000)
            );
            sample.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_HLG.0 as u32).unwrap();
            sample.SetUINT32(&MF_MT_MAX_LUMINANCE_LEVEL, 600).unwrap();
            let hlg = native.sample(&sample, None).unwrap();
            assert_eq!((hlg.format.transfer, hlg.color.max_cll), (Transfer::Hlg, 600));
            sample.SetUINT32(&MF_MT_VIDEO_PRIMARIES, 2).unwrap();
            sample.SetUINT32(&MF_MT_YUV_MATRIX, 1).unwrap();
            let forced = plain.sample(&sample, Some(Transfer::Pq)).unwrap();
            assert_eq!((forced.format.transfer, forced.color.matrix, forced.color.primaries), (Transfer::Pq, 4, 9));
            let sdr = native.sample(&sample, Some(Transfer::Sdr)).unwrap();
            assert_eq!((sdr.format.transfer, sdr.color.max_cll), (Transfer::Sdr, 0));
            media.SetUINT64(&MF_MT_FRAME_SIZE, (3839u64 << 32) | 2160).unwrap();
            assert!(media_format(&media).is_err());
            media.SetUINT64(&MF_MT_FRAME_SIZE, (3840u64 << 32) | 2159).unwrap();
            assert!(media_format(&media).is_err());
            media.SetUINT64(&MF_MT_FRAME_SIZE, (3840u64 << 32) | 2160).unwrap();
            media.SetUINT32(&MF_MT_DEFAULT_STRIDE, 3840).unwrap();
            assert!(media_format(&media).is_err());
            media.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).unwrap();
            assert!(media_format(&media).is_err());
            media.DeleteItem(&MF_MT_TRANSFER_FUNCTION).unwrap();
            media.SetUINT32(&MF_MT_YUV_MATRIX, 2).unwrap();
            media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, 2).unwrap();
            let eight = media_format(&media).unwrap();
            assert_eq!((eight.color.matrix, eight.color.primaries), (2, 2));
            sample.DeleteItem(&MF_MT_TRANSFER_FUNCTION).unwrap();
            assert_eq!(eight.sample(&sample, None).unwrap().color.matrix, 1);
            let empty = MFCreateSample().unwrap();
            assert!(!eight.sample(&empty, Some(Transfer::Pq)).unwrap().format.is_hdr());
        }
    }

    #[test]
    fn p010_capture_copies_both_planes_with_padding_and_rejects_short_frames() {
        let _mf = MediaFoundation::start().unwrap();
        let format = VideoFormat {
            width: 8,
            height: 4,
            rate: Rate::FPS_5994,
            pixel: PixelFormat::P010,
            full_range: false,
            transfer: Transfer::Pq,
        };
        let bytes: Vec<_> = (0..48u16).flat_map(|i| ((64 + i * 13) << 6).to_le_bytes()).collect();
        assert_eq!(format.byte_len(), bytes.len());
        let padded: Vec<_> =
            bytes.as_chunks::<16>().0.iter().flat_map(|row| row.iter().copied().chain([0xff; 8])).collect();
        unsafe {
            let run = |data: &[u8]| {
                let sample = MFCreateSample().unwrap();
                let buffer = MFCreateMemoryBuffer(data.len() as u32).unwrap();
                let mut start = ptr::null_mut();
                buffer.Lock(&mut start, None, None).unwrap();
                ptr::copy_nonoverlapping(data.as_ptr(), start, data.len());
                buffer.Unlock().unwrap();
                buffer.SetCurrentLength(data.len() as u32).unwrap();
                sample.AddBuffer(&buffer).unwrap();
                let mut out = vec![0; format.byte_len()];
                read_sample(&sample, format, 24, &mut out).map(|()| out)
            };
            assert_eq!(run(&padded).unwrap(), bytes);
            assert_eq!(run(&bytes).unwrap(), bytes);
            assert!(run(&padded[..135]).is_err());
            let sample = MFCreateSample().unwrap();
            let buffer = MFCreate2DMediaBuffer(8, 4, MFVideoFormat_P010.data1, false).unwrap();
            let layout: IMF2DBuffer2 = buffer.cast().unwrap();
            layout.ContiguousCopyFrom(&bytes).unwrap();
            sample.AddBuffer(&buffer).unwrap();
            let mut out = vec![0; format.byte_len()];
            read_sample(&sample, format, 16, &mut out).unwrap();
            assert_eq!(out, bytes);
        }
    }

    #[test]
    fn native_scanlines_keep_orientation_and_validate_the_locked_span() {
        let mut packed = [0; 4];
        assert!(copy_rows(&[1, 2, 3, 4], 0, 2, 2, &mut packed));
        assert_eq!(packed, [1, 2, 3, 4]);
        assert!(copy_rows(&[3, 4, 99, 1, 2, 99], 3, -3, 2, &mut packed));
        assert_eq!(packed, [1, 2, 3, 4]);
        assert!(!copy_rows(&[1, 2, 3, 4], 0, 3, 2, &mut packed));
        assert!(!copy_rows(&[1, 2, 3, 4], 1, -2, 2, &mut packed));
    }

    #[test]
    fn low_latency_attribute_is_an_opt_in_reader_configuration() {
        let _mf = MediaFoundation::start().unwrap();
        unsafe {
            assert!(reader_config(None, false).unwrap().GetUINT32(&MF_LOW_LATENCY).is_err());
            assert_eq!(reader_config(None, true).unwrap().GetUINT32(&MF_LOW_LATENCY).unwrap(), 1);
        }
    }

    #[test]
    fn media_foundation_reads_single_and_split_samples_without_a_device() {
        let _mf = MediaFoundation::start().unwrap();
        let format = VideoFormat {
            width: 4,
            height: 2,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Yuy2,
            full_range: false,
            transfer: Default::default(),
        };
        let bytes = [16, 128, 40, 128, 72, 128, 80, 128, 100, 128, 150, 128, 180, 128, 235, 128];
        unsafe {
            let make_sample = |buffers: &[&[u8]]| {
                let sample = MFCreateSample().unwrap();
                for &data in buffers {
                    let buffer = MFCreateMemoryBuffer(data.len() as u32).unwrap();
                    let mut memory = std::ptr::null_mut();
                    buffer.Lock(&mut memory, None, None).unwrap();
                    std::ptr::copy_nonoverlapping(data.as_ptr(), memory, data.len());
                    buffer.Unlock().unwrap();
                    buffer.SetCurrentLength(data.len() as u32).unwrap();
                    sample.AddBuffer(&buffer).unwrap();
                }
                sample
            };
            let pool = BufferPool::default();
            let video = NativeVideo { format, stride: 8, color: ColorInfo::default() };
            let y210 = VideoFormat { pixel: PixelFormat::Y210, ..format };
            let mut packed = [0u8; 32];
            let padded = make_sample(&[&bytes, &[255; 8], &bytes, &[255; 8]]);
            read_sample(&padded, y210, 24, &mut packed).unwrap();
            assert_eq!(packed.as_slice(), bytes.repeat(2));
            assert!(read_sample(&make_sample(&[&bytes]), y210, 16, &mut packed).is_err());
            let single = make_sample(&[&bytes]);
            let first = video.pixels(&single, &pool, None).unwrap();
            assert_eq!(first.bytes.as_slice(), bytes);
            let split = make_sample(&[&bytes[..8], &bytes[8..]]);
            assert!(Arc::ptr_eq(&first, &video.pixels(&split, &pool, Some(&first)).unwrap()));
            let mut different = bytes;
            different[15] += 1;
            let changed = video.pixels(&make_sample(&[&different]), &pool, Some(&first)).unwrap();
            assert_eq!(changed.bytes.as_slice(), different);
            let retagged = NativeVideo { color: ColorInfo { matrix: 2, ..video.color }, ..video };
            assert_eq!(retagged.pixels(&single, &pool, Some(&first)).unwrap().color, retagged.color);
            assert!(video.pixels(&make_sample(&[&bytes[..15]]), &pool, Some(&first)).is_err());
            let sample = MFCreateSample().unwrap();
            let buffer = MFCreate2DMediaBuffer(4, 2, MFVideoFormat_YUY2.data1, false).unwrap();
            let layout: IMF2DBuffer2 = buffer.cast().unwrap();
            layout.ContiguousCopyFrom(&bytes).unwrap();
            sample.AddBuffer(&buffer).unwrap();
            let mut copied = [0; 16];
            read_sample(&sample, format, 8, &mut copied).unwrap();
            assert_eq!(copied, bytes);
        }
    }
}
