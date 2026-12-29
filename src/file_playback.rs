use crate::{
    audio::{self, AudioWorker, AvSync, FileClock, Packet},
    video::{BufferPool, CaptureFrame, ColorInfo, Feed, PixelFormat, Pixels, Rate, Signal, Transfer, VideoFormat},
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ops::ControlFlow,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{E_FAIL, FreeLibrary, HMODULE},
    System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    },
};
use windows_core::{Error, PCSTR, PCWSTR, Result};

const AUDIO_LEAD: Duration = Duration::from_millis(75);
// Feed the file timeline ahead of WASAPI independently of the initial playout
// delay. This leaves room for high-bit-depth decode and upload stalls.
const AUDIO_PREFETCH: Duration = Duration::from_millis(180);
const INITIAL_VIDEO_DELAY: f64 = 0.020;
const VIDEO_SYNC_RATE: f64 = 0.05;

// Decode and WASAPI share no clock state here. Adjust how early we supply
// PCM, never how fast it plays. Start fresh after a seek, track or speed change.
struct FileAhead {
    capacity: f64,
    seconds: f64,
    period: f64,
    underruns: u64,
    tail: Duration,
    updated: Instant,
}

impl FileAhead {
    fn new(report: &audio::AudioReport) -> Self {
        Self {
            capacity: audio::INITIAL_HISTORY,
            seconds: AUDIO_PREFETCH.as_secs_f64(),
            period: 0.,
            underruns: report.underrun_frames,
            tail: Duration::ZERO,
            updated: Instant::now(),
        }
    }

    fn observe(&mut self, elapsed: Duration, sync: &AvSync) {
        self.tail = self.tail.max(elapsed);
        if self.updated.elapsed() < Duration::from_secs(1) {
            return;
        }
        let mut report = sync.report.lock().unwrap();
        self.capacity = sync.history_seconds();
        self.update(report.device_period_frames, report.underrun_frames);
        report.file_prefetch_ms = Some(self.seconds * 1000.);
        self.updated = Instant::now();
    }

    fn update(&mut self, period_frames: u32, underruns: u64) {
        self.period = f64::from(period_frames) / f64::from(audio::SAMPLE_RATE);
        let tail = std::mem::take(&mut self.tail).as_secs_f64();
        let missed = underruns.saturating_sub(self.underruns);
        self.underruns = underruns;
        if self.period <= 0. {
            return;
        }
        // Start with the proven preroll. Protect two endpoint wakes and
        // the slowest recent read. Release extra headroom one period at a time.
        let mut target = AUDIO_PREFETCH.as_secs_f64().max(tail + 2. * self.period);
        if missed != 0 {
            let gap = missed as f64 / f64::from(audio::SAMPLE_RATE);
            target = target.max(self.seconds + gap.max(self.period));
        }
        self.seconds = target.max(self.seconds - self.period).min(self.capacity);
    }

    fn for_packet(&self, packet: &Packet) -> f64 {
        // The resampled rate already accounts for playback speed. Reserve
        // the whole next packet so that large FLAC blocks cannot evict PCM
        // that WASAPI still needs at half speed.
        let span = packet.frames.len() as f64 / f64::from(packet.rate.max(1));
        self.seconds.min((self.capacity - span - self.period).max(0.))
    }
}

enum Command {
    Toggle,
    Speed(u32),
    AudioTrack(usize),
    Seek(Duration),
    Stop,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    #[default]
    Opening,
    Playing,
    Paused,
    Ended,
    Failed(String),
}

pub(crate) struct AudioTrack {
    stream: i32,
    pub label: String,
    pub format: String,
}

#[derive(Clone, Default)]
pub(crate) struct AudioTracks {
    pub list: Arc<[AudioTrack]>,
    pub selected: Option<usize>,
}

impl AudioTracks {
    pub fn format(&self) -> Option<&str> {
        self.list.get(self.selected?).map(|track| track.format.as_str())
    }
}

#[derive(Clone, Default)]
pub(crate) struct Status {
    pub duration: Duration,
    pub phase: Phase,
    pub source_hdr: Option<&'static str>,
    pub tracks: AudioTracks,
    position: Duration,
    started: Option<Instant>,
    speed: u32,
}

impl Status {
    pub fn position(&self) -> Duration {
        let elapsed = self.started.map_or(Duration::ZERO, |start| start.elapsed());
        (self.position + elapsed.mul_f64(self.speed as f64 / 100.)).min(self.duration)
    }
}

pub(crate) struct Playback {
    commands: Sender<Command>,
    status: Arc<Mutex<Status>>,
    thread: Option<JoinHandle<()>>,
}

impl Playback {
    #[cfg(test)]
    pub(crate) fn paused_fixture(position: Duration, duration: Duration) -> Self {
        let (commands, _) = mpsc::channel();
        let status = Status { phase: Phase::Paused, position, duration, ..Default::default() };
        Self { commands, status: Arc::new(Mutex::new(status)), thread: None }
    }

    pub fn start(path: PathBuf, feed: Arc<Feed>, sync: Arc<AvSync>) -> Self {
        let source = path;
        let (commands, incoming) = mpsc::channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let output = status.clone();
        let thread = thread::spawn(move || {
            let result = (|| {
                let decoder = Decoder::open(&source)?;
                Session {
                    awaiting_device: std::env::var_os("HALCYON_SOFTWARE_DECODE").as_deref()
                        != Some(std::ffi::OsStr::new("1")),
                    decoder,
                    feed: &feed,
                    sync: &sync,
                    status: &output,
                    commands: &incoming,
                    sequence: 0,
                    source_hdr: None,
                    speed: 100,
                }
                .run(Duration::ZERO, true)
            })();
            if let Err(error) = result {
                let detail = error.to_string();
                feed.signal(Signal::Error, detail.clone());
                let mut status = output.lock().unwrap();
                status.position = status.position();
                status.started = None;
                status.phase = Phase::Failed(detail);
            }
        });
        Self { commands, status, thread: Some(thread) }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn toggle(&self) {
        let _ = self.commands.send(Command::Toggle);
    }

    pub fn set_speed(&self, percent: u32) {
        let _ = self.commands.send(Command::Speed(percent.clamp(50, 200)));
    }

    pub fn select_audio(&self, index: usize) {
        let _ = self.commands.send(Command::AudioTrack(index));
    }

    pub fn seek(&self, position: Duration) {
        let _ = self.commands.send(Command::Seek(position));
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn media_time(ticks: u64) -> Duration {
    Duration::from_nanos(ticks.saturating_mul(100))
}

#[repr(C)]
#[derive(Default)]
struct SampleInfo {
    time: i64,
    data: *const u8,
    bytes: u32,
    width: u32,
    height: u32,
    period: u32,
    full_range: u32,
    rate: u32,
    discontinuity: u32,
    transfer: u32,
    p010: u32,
    color: ColorInfo,
    dovi: *const crate::video::DoviMapping,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct DecodedPlanes {
    texture: *mut c_void,
    fence: *mut c_void,
    ready: u64,
}

#[repr(C)]
#[derive(Default)]
struct Picture {
    planes: DecodedPlanes,
    skipped: u32,
    resets: u32,
    fallback: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DecodeStats {
    pub hardware: bool,
    pub skipped: u32,
    pub resets: u32,
    pub fallback: bool,
    pub estimated_rate: bool,
    pub luma_unavailable: bool,
    pub discontinuity: bool,
}

// FFmpeg pool leases are reference counted. Published surfaces are immutable
// and the final AVFrame release can run on either the decoder or render thread.
// The decoder library has to outlive both its stream and the last GPU lease.
pub(crate) struct Surface {
    pub planes: DecodedPlanes,
    pub luma: Vec<u8>,
    sample: *mut c_void,
    release: Release,
    _module: Arc<Module>,
}
unsafe impl Send for Surface {}
unsafe impl Sync for Surface {}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { (self.release)(self.sample) }
    }
}

unsafe extern "C" {
    fn hal_sample_luma(
        sampler: *mut *mut c_void,
        planes: *const DecodedPlanes,
        columns: u32,
        count: u32,
        bytes: *mut u8,
    ) -> i32;
    fn hal_free_luma(sampler: *mut c_void);
}

#[derive(Default)]
struct LumaSampler {
    handle: *mut c_void,
    disabled: bool,
}

impl LumaSampler {
    fn read(&mut self, planes: &DecodedPlanes, format: VideoFormat) -> Vec<u8> {
        if self.disabled {
            return Vec::new();
        }
        let columns = format.width.saturating_sub(8).div_ceil(24);
        let count = columns * format.height.saturating_sub(8).div_ceil(24);
        let mut grid = vec![0; count as usize];
        if count != 0 && unsafe { hal_sample_luma(&mut self.handle, planes, columns, count, grid.as_mut_ptr()) } != 1 {
            // Preserve playback if the optional compute queue is unavailable.
            self.disabled = true;
            grid.clear();
        }
        grid
    }
}

impl Drop for LumaSampler {
    fn drop(&mut self) {
        unsafe { hal_free_luma(self.handle) }
    }
}

struct Module(HMODULE);
unsafe impl Send for Module {}
unsafe impl Sync for Module {}
impl Drop for Module {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

type Open = unsafe extern "C" fn(*const c_char, *mut *mut c_void, *mut i64) -> i32;
#[repr(C)]
#[derive(Default)]
struct AudioInfo {
    codec: *const c_char,
    language: *const c_char,
    title: *const c_char,
    rate: u32,
    channels: u32,
    selected: u32,
}
type NextAudio = unsafe extern "C" fn(*const c_void, u32, *mut AudioInfo) -> i32;
type SelectAudio = unsafe extern "C" fn(*mut c_void, i32) -> i32;
type Seek = unsafe extern "C" fn(*mut c_void, i64) -> i32;
type Read = unsafe extern "C" fn(*mut c_void, i32, *mut *mut c_void, *mut SampleInfo) -> i32;
type VideoBuffer = unsafe extern "C" fn(*mut c_void, usize) -> *mut u8;
type ReadVideo = unsafe extern "C" fn(*mut c_void, VideoBuffer, *mut c_void, *mut *mut c_void, *mut SampleInfo) -> i32;

// Called synchronously by swscale's wrapper, before it writes any output.
// The extra padding remains allocated but is excluded from the uploaded planes.
unsafe extern "C" fn video_buffer(owner: *mut c_void, capacity: usize) -> *mut u8 {
    let bytes = unsafe { &mut *owner.cast::<Vec<u8>>() };
    if capacity > 16384 * 16384 * 3 + 256 || bytes.try_reserve(capacity.saturating_sub(bytes.len())).is_err() {
        return std::ptr::null_mut();
    }
    bytes.resize(capacity, 0);
    bytes.as_mut_ptr()
}

type Release = unsafe extern "C" fn(*mut c_void);
type LiveOpenThreads = unsafe extern "C" fn(i32, i32, *mut *mut c_void) -> i32;
type LiveOpen = unsafe extern "C" fn(i32, *mut *mut c_void) -> i32;
type LiveDecode = unsafe extern "C" fn(*mut c_void, *const u8, i32, VideoBuffer, *mut c_void, *mut SampleInfo) -> i32;
type LastError = unsafe extern "C" fn() -> *const c_char;

struct Ffmpeg {
    live_open: LiveOpen,
    live_open_threads: Option<LiveOpenThreads>,
    live_decode: LiveDecode,
    live_close: Release,
    _module: Arc<Module>,
    enable: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32,
    picture: unsafe extern "C" fn(*const c_void, *mut Picture),
    next_audio: NextAudio,
    select_audio: SelectAudio,
    open: Open,
    seek: Seek,
    read: Read,
    video: ReadVideo,
    free: Release,
    close: Release,
    error: LastError,
}
pub(crate) type RecordFn = unsafe extern "C" fn(
    *mut c_void,
    *const u16,
    u32,
    u64,
    i32,
    i32,
    extern "C" fn(*mut c_void, u32, u64),
    *mut c_void,
) -> i32;

pub(crate) fn mux_recording(run: impl FnOnce(RecordFn) -> i32) -> std::result::Result<(), String> {
    let api = Ffmpeg::load(&crate::storage::runtime("ffmpeg")).map_err(|e| e.to_string())?;
    let symbol = unsafe { GetProcAddress(api._module.0, PCSTR(c"hal_ff_record".as_ptr().cast())) }
        .ok_or("Update the FFmpeg runtime")?;
    let mux = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, RecordFn>(symbol) };
    api.check(run(mux)).map(|_| ()).map_err(|e| e.to_string())
}

impl Ffmpeg {
    fn load(directory: &Path) -> Result<Rc<Self>> {
        let path = directory.join("halcyon_decoder.dll");
        let wide = crate::wide(&path);
        let module = Module(
            unsafe {
                LoadLibraryExW(
                    PCWSTR(wide.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .map_err(|e| Error::new(e.code(), format!("Open FFmpeg decoder at {} ({e})", path.display())))?,
        );
        macro_rules! symbol {
            ($name:expr, $ty:ty) => {{
                let value = unsafe { GetProcAddress(module.0, PCSTR($name.as_ptr().cast())) }
                    .ok_or_else(|| Error::new(E_FAIL, "Incomplete FFmpeg decoder runtime"))?;
                unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(value) }
            }};
        }
        Ok(Rc::new(Self {
            live_open: symbol!(c"hal_live_open", LiveOpen),
            live_open_threads: unsafe {
                GetProcAddress(module.0, PCSTR(c"hal_live_open_threads".as_ptr().cast()))
                    .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, LiveOpenThreads>(f))
            },
            live_decode: symbol!(c"hal_live_decode", LiveDecode),
            live_close: symbol!(c"hal_live_close", Release),
            open: symbol!(c"hal_ff_open", Open),
            seek: symbol!(c"hal_ff_seek", Seek),
            next_audio: symbol!(c"hal_ff_next_audio", NextAudio),
            select_audio: symbol!(c"hal_ff_select_audio", SelectAudio),
            video: symbol!(c"hal_ff_read_video", ReadVideo),
            read: symbol!(c"hal_ff_read", Read),
            free: symbol!(c"hal_ff_free", Release),
            close: symbol!(c"hal_ff_close", Release),
            error: symbol!(c"hal_ff_error", LastError),
            enable: symbol!(c"hal_ff_enable_d3d12", unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32),
            picture: symbol!(c"hal_ff_picture", unsafe extern "C" fn(*const c_void, *mut Picture)),
            _module: Arc::new(module),
        }))
    }
    fn check(&self, code: i32) -> Result<i32> {
        if code >= 0 {
            return Ok(code);
        }
        let message = unsafe { CStr::from_ptr((self.error)()) }.to_string_lossy();
        Err(Error::new(E_FAIL, message.as_ref()))
    }
}

// CPU planes use the Rust buffer pool. Native GPU frames transfer their
// sample handle to Surface when queued, so sample metadata stays valid.
pub(crate) struct LiveDecoder {
    pub threads: u8,
    api: Rc<Ffmpeg>,
    handle: *mut c_void,
    pool: BufferPool,
}

impl LiveDecoder {
    pub fn open(dir: &Path, hevc: bool, requested: u8) -> Result<Self> {
        let api = Ffmpeg::load(dir)?;
        let mut handle = std::ptr::null_mut();
        let threads = api.check(unsafe {
            if let Some(open) = api.live_open_threads {
                open(hevc.into(), requested.into(), &mut handle)
            } else {
                (api.live_open)(hevc.into(), &mut handle)
            }
        })? as u8;
        Ok(Self { api, handle, threads, pool: BufferPool::default() })
    }

    pub fn decode(&mut self, packet: &[u8], rate: Rate) -> Result<Option<(VideoFormat, Pixels)>> {
        let mut pixels = self.pool.buffer(0);
        let mut info = SampleInfo::default();
        let owner = std::ptr::from_mut(&mut pixels.bytes).cast();
        let rc = self.api.check(unsafe {
            (self.api.live_decode)(self.handle, packet.as_ptr(), packet.len() as i32, video_buffer, owner, &mut info)
        })?;
        if rc == 0 {
            return Ok(None);
        }
        pixels.bytes.truncate(info.bytes as usize);
        let format = VideoFormat {
            width: info.width,
            height: info.height,
            rate,
            pixel: PixelFormat::Nv12,
            full_range: info.full_range != 0,
            transfer: Transfer::Sdr,
        };
        Ok(Some((format, pixels)))
    }
}

impl Drop for LiveDecoder {
    fn drop(&mut self) {
        unsafe {
            (self.api.live_close)(self.handle);
        }
    }
}

struct Sample {
    api: Rc<Ffmpeg>,
    handle: *mut c_void,
    info: SampleInfo,
    position: Duration,
}
impl Drop for Sample {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.free)(self.handle) }
        }
    }
}

struct VideoSample {
    source: Sample,
    pixels: Pixels,
    format: VideoFormat,
}

struct AudioSample {
    position: Duration,
    packet: Packet,
}

struct Decoder {
    pool: BufferPool,
    sampler: LumaSampler,
    detect_cuts: bool,
    video_bytes: usize,
    api: Rc<Ffmpeg>,
    handle: *mut c_void,
    audio: bool,
    tracks: AudioTracks,
    audio_ended: bool,
    period: Duration,
    duration: Duration,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { (self.api.close)(self.handle) }
    }
}

impl Decoder {
    fn open(path: &Path) -> Result<Self> {
        let api = Ffmpeg::load(&crate::storage::runtime("ffmpeg"))?;
        let path = CString::new(path.to_str().ok_or_else(|| Error::new(E_FAIL, "Invalid video file name"))?)
            .map_err(|_| Error::new(E_FAIL, "Invalid video file name"))?;
        let mut handle = std::ptr::null_mut();
        let mut duration = 0;
        let audio = api.check(unsafe { (api.open)(path.as_ptr(), &mut handle, &mut duration) })? != 0;
        let mut list = Vec::new();
        let mut selected = None;
        let mut start = 0;
        loop {
            let mut info = AudioInfo::default();
            let stream = unsafe { (api.next_audio)(handle, start, &mut info) };
            if stream < 0 {
                break;
            }
            start = stream as u32 + 1;
            if info.selected != 0 {
                selected = Some(list.len());
            }
            // Copy metadata while FFmpeg still owns the stream dictionary. Keep
            // user-provided titles short and single-line in the native menu.
            let tag = |ptr: *const c_char| {
                if ptr.is_null() {
                    return String::new();
                }
                unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(64)
                    .collect::<String>()
            };
            let codec = tag(info.codec).to_ascii_uppercase();
            let format = format!("{codec} · {} kHz · {} ch", info.rate as f64 / 1000., info.channels);
            let mut label = format!("{}", list.len() + 1);
            for value in [tag(info.language), tag(info.title)] {
                if !value.is_empty() && !value.eq_ignore_ascii_case("und") {
                    label.push_str(" · ");
                    label.push_str(&value);
                }
            }
            label.push_str(" · ");
            label.push_str(&format);
            list.push(AudioTrack { stream, label, format });
        }
        let tracks = AudioTracks { list: list.into(), selected };
        Ok(Self {
            pool: BufferPool::default(),
            sampler: LumaSampler::default(),
            detect_cuts: false,
            video_bytes: 0,
            api,
            handle,
            audio,
            tracks,
            audio_ended: false,
            period: Duration::ZERO,
            duration: media_time(duration as u64),
        })
    }

    fn select_audio(&mut self, index: usize) -> Result<()> {
        let track = self.tracks.list.get(index).ok_or_else(|| Error::new(E_FAIL, "Invalid audio track"))?;
        if self.tracks.selected != Some(index) || !self.audio {
            self.api.check(unsafe { (self.api.select_audio)(self.handle, track.stream) })?;
            self.tracks.selected = Some(index);
            self.audio = true;
            self.audio_ended = false;
        }
        Ok(())
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        let limit = self.duration.saturating_sub(self.period.max(Duration::from_millis(250)));
        let ticks = (position.min(limit).as_nanos() / 100) as i64;
        self.api.check(unsafe { (self.api.seek)(self.handle, ticks) })?;
        self.audio_ended = false;
        Ok(())
    }

    fn enable_d3d12(&self, device: &crate::gpu::DecodeDevice) -> Result<bool> {
        self.api.check(unsafe { (self.api.enable)(self.handle, device.0.as_ptr()) }).map(|v| v != 0)
    }

    fn mute(&mut self) {
        self.audio = false;
    }

    fn read(&mut self, pixels: Option<&mut Pixels>) -> Result<Option<Sample>> {
        let mut handle = std::ptr::null_mut();
        let mut info = SampleInfo::default();
        let audio = pixels.is_none();
        let result = unsafe {
            match pixels {
                Some(p) => {
                    (self.api.video)(self.handle, video_buffer, (&raw mut p.bytes).cast(), &mut handle, &mut info)
                }
                None => (self.api.read)(self.handle, 1, &mut handle, &mut info),
            }
        };
        if self.api.check(result)? == 0 {
            if audio {
                self.audio_ended = true;
            }
            return Ok(None);
        }
        let position = media_time(info.time.max(0) as u64);
        Ok(Some(Sample { api: self.api.clone(), handle, info, position }))
    }

    fn video(&mut self) -> Result<Option<VideoSample>> {
        let mut pixels = self.pool.buffer(self.video_bytes);
        let Some(mut source) = self.read(Some(&mut pixels))? else {
            return Ok(None);
        };
        let info = &source.info;
        if info.color.metadata & ColorInfo::PROFILE5 != 0 && info.dovi.is_null() {
            return Err(Error::new(E_FAIL, "Invalid Dolby Vision Profile 5 mapping or missing P010 output."));
        }
        let rate = Rate::ratio(10_000_000, info.period).unwrap_or(Rate { num: 30, den: 1 });
        let format = VideoFormat {
            width: info.width,
            height: info.height,
            rate,
            pixel: if info.p010 != 0 { PixelFormat::P010 } else { PixelFormat::Nv12 },
            full_range: info.full_range != 0,
            transfer: match info.transfer {
                15 => Transfer::Pq,
                16 => Transfer::Hlg,
                _ => Transfer::Sdr,
            },
        };
        let mut picture = Picture::default();
        unsafe { (self.api.picture)(source.handle, &mut picture) };
        pixels.decode = DecodeStats {
            hardware: !picture.planes.texture.is_null(),
            skipped: picture.skipped,
            resets: picture.resets,
            fallback: picture.fallback & 1 != 0,
            estimated_rate: picture.fallback & 2 != 0,
            luma_unavailable: false,
            discontinuity: info.discontinuity != 0,
        };
        if picture.planes.texture.is_null() {
            if format.byte_len() != info.bytes as usize
                || pixels.bytes.len() < format.byte_len()
                || info.data != pixels.bytes.as_ptr()
                || info.data.is_null()
            {
                return Err(Error::new(E_FAIL, "Invalid FFmpeg video frame."));
            }
            self.video_bytes = format.byte_len();
            pixels.bytes.truncate(self.video_bytes);
        } else {
            let luma = if self.detect_cuts { self.sampler.read(&picture.planes, format) } else { Vec::new() };
            pixels.decode.luma_unavailable = self.detect_cuts && self.sampler.disabled;
            pixels.surface = Some(Surface {
                planes: picture.planes,
                luma,
                sample: std::mem::replace(&mut source.handle, std::ptr::null_mut()),
                release: self.api.free,
                _module: self.api._module.clone(),
            });
            self.video_bytes = 0;
            pixels.bytes.clear();
        }
        self.period = rate.period();
        pixels.color = info.color;
        pixels.dovi = unsafe { info.dovi.as_ref() }.map(|mapping| Box::new(mapping.clone()));
        Ok(Some(VideoSample { source, format, pixels }))
    }

    fn audio(&mut self, start: Duration) -> Result<Option<AudioSample>> {
        if !self.audio || self.audio_ended {
            return Ok(None);
        }
        while let Some(source) = self.read(None)? {
            let info = &source.info;
            let rate = info.rate;
            if rate == 0 || info.data.is_null() || info.bytes % 8 != 0 {
                return Err(Error::new(E_FAIL, "Invalid FFmpeg audio frame."));
            }
            let frames = unsafe { std::slice::from_raw_parts(info.data.cast::<[f32; 2]>(), info.bytes as usize / 8) };
            let skipped = (start.saturating_sub(source.position).as_nanos() * u128::from(rate)).div_ceil(1_000_000_000);
            if skipped >= frames.len() as u128 {
                continue;
            }
            let position = source.position + Duration::from_secs_f64(skipped as f64 / f64::from(rate));
            let packet = Packet {
                time: 0.0,
                rate,
                frames: frames[skipped as usize..].to_vec(),
                discontinuity: info.discontinuity != 0,
            };
            return Ok(Some(AudioSample { position, packet }));
        }
        Ok(None)
    }
}

// A command can interrupt a seek between decoder reads. Keep both decoded
// frames on the stack and pass the interrupt straight to the command loop.
type Preroll = ControlFlow<Command, (Option<VideoSample>, Option<VideoSample>)>;

struct Session<'a> {
    awaiting_device: bool,
    decoder: Decoder,
    feed: &'a Feed,
    sync: &'a Arc<AvSync>,
    status: &'a Mutex<Status>,
    commands: &'a Receiver<Command>,
    sequence: u64,
    source_hdr: Option<&'static str>,
    speed: u32,
}

impl Session<'_> {
    fn update(&self, phase: Phase, position: Duration, started: Option<Instant>) {
        *self.status.lock().unwrap() = Status {
            duration: self.decoder.duration,
            phase,
            position,
            started,
            speed: self.speed,
            source_hdr: self.source_hdr,
            tracks: self.decoder.tracks.clone(),
        };
    }

    fn run(&mut self, initial: Duration, mut playing: bool) -> Result<()> {
        let mut position = initial.min(self.decoder.duration);
        let mut reposition = true;
        let duration = self.decoder.duration;
        loop {
            let phase = if position == duration {
                Phase::Ended
            } else if playing {
                Phase::Playing
            } else {
                Phase::Paused
            };
            self.update(phase, position, None);
            let mut interrupted = false;
            let command = if reposition {
                self.feed.discontinuity();
                match self.preroll(position)? {
                    Preroll::Break(command) => {
                        interrupted = true;
                        Some(command)
                    }
                    Preroll::Continue((preview, next)) => {
                        if let Some(preview) = preview {
                            self.show(preview, None)?;
                        } else if self.sequence == 0 {
                            return Err(Error::new(E_FAIL, "The file contains no decodable video frames."));
                        }
                        if playing && position < duration {
                            let (command, reached) = self.play(position, next)?;
                            position = reached;
                            playing = position < duration;
                            command
                        } else {
                            playing = false;
                            self.commands.recv().ok()
                        }
                    }
                }
            } else {
                self.commands.recv().ok()
            };
            let Some(command) = command else {
                return Ok(());
            };
            reposition = interrupted;
            for command in std::iter::once(command).chain(self.commands.try_iter()) {
                match command {
                    Command::Speed(speed) => {
                        self.speed = speed;
                        reposition |= playing;
                    }
                    Command::AudioTrack(index) => {
                        // play() has retired the old audio queue. Reuse the seek
                        // path at the current media time, or defer it until Play.
                        if let Err(error) = self.decoder.select_audio(index) {
                            self.sync.error(error.to_string());
                        }
                        reposition |= playing;
                    }
                    Command::Seek(target) => {
                        position = target.min(duration);
                        reposition = true;
                    }
                    Command::Toggle => {
                        // The Replay action can arrive while the last seek is still decoding.
                        if position == duration {
                            position = Duration::ZERO;
                            playing = true;
                        } else {
                            playing = !playing;
                        }
                        reposition |= playing;
                    }
                    Command::Stop => return Ok(()),
                }
            }
        }
    }

    fn next_video(&mut self) -> Result<Option<VideoSample>> {
        self.decoder.detect_cuts = self.feed.needs_file_history();
        self.decoder.video()
    }

    fn preroll(&mut self, position: Duration) -> Result<Preroll> {
        // Only replace the codec before a seek that was going to flush it
        // anyway. No artificial seek, replay or extra preroll on the audio clock.
        if self.awaiting_device {
            let wait = if self.sequence == 0 {
                (self.decoder.period * 6).clamp(Duration::from_millis(40), Duration::from_millis(250))
            } else {
                Duration::ZERO
            };
            match self.feed.decoder_device(wait) {
                Ok(Some(device)) => {
                    self.awaiting_device = false;
                    // configure_video commits a replacement only after opening it.
                    self.decoder.enable_d3d12(&device)?;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                _ => self.awaiting_device = false,
            }
        }
        self.decoder.seek(position)?;
        let mut previous = None;
        loop {
            if let Ok(command) = self.commands.try_recv() {
                return Ok(Preroll::Break(command));
            }
            let Some(frame) = self.next_video()? else {
                return Ok(Preroll::Continue((previous, None)));
            };
            if frame.source.position >= position {
                if frame.source.position > position && previous.is_some() {
                    return Ok(Preroll::Continue((previous, Some(frame))));
                }
                return Ok(Preroll::Continue((Some(frame), self.next_video()?)));
            }
            previous = Some(frame);
        }
    }

    fn show(&mut self, video: VideoSample, file_release: Option<Instant>) -> Result<()> {
        let arrival = Instant::now();
        let mut format = video.format;
        // Media positions remain in file time. Feed timing and the audio
        // resampler both use wall time so interpolation tracks playback speed.
        if self.speed != 100 {
            let rate = format.rate;
            format.rate =
                Rate::ratio(rate.num.saturating_mul(self.speed), rate.den.saturating_mul(100)).unwrap_or(rate);
        }
        let color = video.source.info.color;
        let hdr = match format.transfer {
            Transfer::Pq if color.metadata & ColorInfo::PROFILE5 != 0 => Some("Dolby Vision P5"),
            Transfer::Pq if color.metadata & ColorInfo::DOLBY_VISION != 0 => Some("Dolby Vision · HDR10"),
            Transfer::Pq if color.metadata & ColorInfo::HDR10_PLUS != 0 => Some("HDR10+"),
            Transfer::Pq => Some(if format.pixel == PixelFormat::P010 { "HDR10" } else { "PQ" }),
            Transfer::Hlg if color.metadata & ColorInfo::DOLBY_VISION != 0 => Some("Dolby Vision · HLG"),
            Transfer::Hlg => Some("HLG"),
            Transfer::Sdr => None,
        };
        if self.source_hdr != hdr {
            self.source_hdr = hdr;
            self.status.lock().unwrap().source_hdr = hdr;
        }
        let pixels = video.pixels;
        self.feed.push(CaptureFrame {
            file_release,
            format,
            sequence: self.sequence,
            pts: video.source.position.div_f64(self.speed as f64 / 100.),
            arrival,
            copy_time: arrival.elapsed(),
            pixels: Arc::new(pixels),
        });
        self.sequence += 1;
        Ok(())
    }

    fn next_audio(&mut self, position: Duration) -> Option<AudioSample> {
        match self.decoder.audio(position) {
            Ok(mut sample) => {
                if let Some(s) = &mut sample {
                    s.packet.rate = ((u64::from(s.packet.rate) * u64::from(self.speed) + 50) / 100) as u32;
                }
                sample
            }
            Err(error) => {
                self.decoder.mute();
                self.sync.error(error.to_string());
                None
            }
        }
    }

    fn play(&mut self, position: Duration, mut video: Option<VideoSample>) -> Result<(Option<Command>, Duration)> {
        let mut power = crate::power::PlaybackPower::default();
        power.set_playing(true);
        let (sender, receiver) = audio::pcm_channel();
        let (audio, clock) = if self.decoder.audio {
            let clock = Arc::new(FileClock::new(AUDIO_LEAD));
            match AudioWorker::start(audio::Source::File(receiver, clock.clone()), self.sync.clone()) {
                Ok(worker) => (Some(worker), Some(clock)),
                Err(error) => {
                    self.sync.error(error.to_string());
                    self.decoder.mute();
                    (None, None)
                }
            }
        } else {
            (None, None)
        };
        let mut ahead = FileAhead::new(&self.sync.snapshot());
        let mut pcm = audio.as_ref().and_then(|_| self.next_audio(position));
        let mut retry_audio = Duration::ZERO;
        let mut sender = audio.as_ref().map(|_| sender);
        let started = Instant::now();
        let audio_start = audio::host_time();
        let speed = self.speed as f64 / 100.;
        let offset_of = |pts: Duration| pts.saturating_sub(position).as_secs_f64() / speed;
        let duration = self.decoder.duration;
        let playout_delay = if audio.is_some() { AUDIO_LEAD } else { Duration::ZERO };
        let mut video_offset = clock
            .as_ref()
            .map_or(0.0, |clock| clock.audio_delay() - self.sync.file_video_delay().unwrap_or(INITIAL_VIDEO_DELAY));
        let mut adjusted_at = started;
        self.update(Phase::Playing, position, Some(started + playout_delay));
        loop {
            let now = Instant::now();
            let audio_delay = clock.as_ref().map_or(0.0, |clock| clock.audio_delay());
            if clock.is_some() {
                // Follow the audio output clock by advancing or delaying video submission.
                let target = audio_delay - self.sync.file_video_delay().unwrap_or(INITIAL_VIDEO_DELAY);
                let limit = now.duration_since(adjusted_at).as_secs_f64() * VIDEO_SYNC_RATE;
                video_offset += (target - video_offset).clamp(-limit, limit);
                adjusted_at = now;
            }
            let end_at = Duration::from_secs_f64((offset_of(duration) + audio_delay).max(0.0));
            let video_at = video.as_ref().map_or(end_at, |frame| {
                let offset = offset_of(frame.source.position);
                Duration::from_secs_f64((offset + video_offset).max(0.0))
            });
            let audio_at = pcm.as_ref().map_or(end_at, |sample| {
                let offset = offset_of(sample.position);
                Duration::from_secs_f64((offset + audio_delay - ahead.for_packet(&sample.packet)).max(0.0))
                    .max(retry_audio)
            });
            let due = end_at.min(video_at).min(audio_at);
            match self.commands.recv_timeout(due.saturating_sub(now.duration_since(started))) {
                outcome @ (Ok(_) | Err(RecvTimeoutError::Disconnected)) => {
                    let delay = clock.as_ref().map_or(0.0, |clock| clock.audio_delay());
                    let played = Duration::from_secs_f64((started.elapsed().as_secs_f64() - delay).max(0.0));
                    return Ok((outcome.ok(), (position + played.mul_f64(speed)).min(duration)));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if due == end_at {
                power.set_playing(false);
                self.update(Phase::Ended, duration, None);
                if audio.is_some() {
                    // Let WASAPI finish the packets queued ahead of the final frame.
                    if let Ok(command) = self.commands.recv_timeout(Duration::from_millis(150)) {
                        return Ok((Some(command), duration));
                    }
                    drop(audio);
                }
                return Ok((self.commands.recv().ok(), duration));
            }
            // Refill PCM first whenever both streams are overdue. Comparing
            // PTS alone can starve WASAPI for the entire duration of a slow clip.
            if pcm.is_none() || (video.is_some() && video_at < audio_at && audio_at > started.elapsed()) {
                let frame = video.take().unwrap();
                if let Some(clock) = &clock {
                    let offset = offset_of(frame.source.position);
                    clock.set_video_release_delay(started.elapsed().as_secs_f64() - offset);
                }
                self.show(frame, Some(started + video_at))?;
                let read_started = Instant::now();
                video = self.next_video()?;
                if sender.is_some() {
                    ahead.observe(read_started.elapsed(), self.sync);
                }
                if pcm.is_none() && sender.is_some() {
                    pcm = self.next_audio(position);
                    if self.decoder.audio_ended {
                        sender = None;
                    }
                }
            } else {
                let sample = pcm.take().unwrap();
                let mut packet = sample.packet;
                packet.time = audio_start + offset_of(sample.position);
                if let Some(tx) = &sender {
                    match tx.try_send(packet) {
                        Ok(()) => {}
                        Err(mpsc::TrySendError::Full(packet)) => {
                            // Keep this packet, including discontinuity, instead of
                            // silently dropping samples when WASAPI is catching up.
                            pcm = Some(AudioSample { position: sample.position, packet });
                            // Wait through the normal scheduler so video, seek and
                            // stop remain responsive even if the device stalls.
                            retry_audio = started.elapsed() + Duration::from_millis(1);
                            continue;
                        }
                        Err(mpsc::TrySendError::Disconnected(_)) => {
                            self.decoder.mute();
                            sender = None;
                        }
                    }
                }
                let read_started = Instant::now();
                pcm = self.next_audio(position);
                ahead.observe(read_started.elapsed(), self.sync);
                if self.decoder.audio_ended {
                    sender = None;
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn vfg_test_stream(path: &Path, start: Option<Duration>) -> impl Iterator<Item = CaptureFrame> {
    let mut decoder = Decoder::open(path).unwrap();
    if let Some(at) = start {
        decoder.seek(at).unwrap();
    }
    let mut sequence = 0;
    std::iter::from_fn(move || {
        let video = loop {
            let next = decoder.video().unwrap()?;
            if start.is_none_or(|at| next.source.position >= at) {
                break next;
            }
        };
        let format = video.format;
        let pixels = video.pixels;
        let frame = CaptureFrame {
            file_release: None,
            format,
            sequence,
            pts: video.source.position,
            arrival: Instant::now(),
            copy_time: Duration::ZERO,
            pixels: Arc::new(pixels),
        };
        sequence += 1;
        Some(frame)
    })
}

#[cfg(test)]
pub(crate) fn vfg_test_frames<const N: usize>(path: &Path, at: Duration) -> [CaptureFrame; N] {
    let mut frames = vfg_test_stream(path, Some(at));
    std::array::from_fn(|_| frames.next().expect("Reached end of VFG fixture"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media_dir() -> PathBuf {
        PathBuf::from(std::env::var_os("HALCYON_MEDIA_TEST_DIR").expect("Set HALCYON_MEDIA_TEST_DIR to the test clips"))
    }

    #[test]
    fn file_prefetch_recovers_and_reserves_a_full_packet() {
        let mut ahead = FileAhead::new(&audio::AudioReport::default());
        let mut packet = Packet { rate: 48000, frames: vec![[0., 0.]; 480], time: 0., discontinuity: false };
        assert_eq!(ahead.for_packet(&packet), 0.180);
        ahead.update(480, 480);
        assert!(ahead.for_packet(&packet) > 0.180);
        ahead.tail = Duration::from_millis(210);
        ahead.update(480, 480);
        assert!((ahead.for_packet(&packet) - 0.230).abs() < 1e-6);
        ahead.update(480, 48000);
        assert!(ahead.for_packet(&packet) <= 0.230);
        for _ in 0..10 {
            ahead.update(480, 48000);
        }
        assert_eq!(ahead.for_packet(&packet), 0.180);
        packet.rate = 24000;
        packet.frames.resize(4608, [0., 0.]);
        assert!((ahead.for_packet(&packet) - 0.048).abs() < 1e-6);
    }

    #[test]
    #[ignore = "Requires audio-tracks.mkv with English AAC and Mandarin FLAC tracks in HALCYON_MEDIA_TEST_DIR"]
    fn ffmpeg_switches_the_actual_audio_stream_at_the_playhead() {
        let root = media_dir();
        let mut d = Decoder::open(&root.join("audio-tracks.mkv")).unwrap();
        assert_eq!(d.tracks.list.len(), 2);
        assert_eq!(d.tracks.selected, Some(1));
        assert!(d.tracks.list[0].label.contains("English"));
        assert!(d.tracks.list[1].label.contains("国语"));
        for (index, ms, hz, format) in [
            (1, 0, 48000, "FLAC · 48 kHz · 1 ch"),
            (0, 2400, 44100, "AAC · 44.1 kHz · 2 ch"),
            (1, 2400, 48000, "FLAC · 48 kHz · 1 ch"),
            (0, 0, 44100, "AAC · 44.1 kHz · 2 ch"),
        ] {
            let at = Duration::from_millis(ms);
            d.select_audio(index).unwrap();
            assert_eq!(d.tracks.format(), Some(format));
            assert!(d.select_audio(2).is_err());
            assert_eq!(d.tracks.selected, Some(index));
            d.seek(at).unwrap();
            let decoded = d.audio(at).unwrap().unwrap();
            assert_eq!(decoded.packet.rate, hz);
            assert!(decoded.position >= at && decoded.position - at < Duration::from_millis(50));
            assert!(decoded.packet.discontinuity);
            assert!(d.video().unwrap().unwrap().source.position.abs_diff(at) < Duration::from_millis(150));
        }
    }

    #[test]
    #[ignore = "Requires bundled FFmpeg and HALCYON_MEDIA_TEST_DIR fixtures"]
    fn ffmpeg_audio_video_seek_and_replay() {
        let root = media_dir();
        for (file, hz) in [("sample-44k.mp4", 44100), ("sample-48k.mp4", 48000), ("silent-4x3.mp4", 0)] {
            let mut d = Decoder::open(&root.join(file)).unwrap();
            assert_eq!(d.audio, hz != 0);
            assert_eq!(d.tracks.format().is_some(), hz != 0);
            if let Some(info) = d.tracks.format() {
                assert!(info.contains(&format!("{} kHz", hz as f64 / 1000.)) && info.ends_with(" ch"), "{info}");
            }
            for pos in [Duration::ZERO, d.duration / 2, Duration::ZERO] {
                d.seek(pos).unwrap();
                let mut previous = None;
                for _ in 0..10 {
                    let frame = d.video().unwrap().unwrap();
                    assert_eq!(frame.source.info.data, frame.pixels.bytes.as_ptr());
                    assert_eq!(frame.format.byte_len(), frame.pixels.bytes.len());
                    assert!(frame.format.width >= 320 && frame.format.height >= 180);
                    assert_eq!(frame.format.pixel, PixelFormat::Nv12);
                    if let Some(p) = previous {
                        assert!(frame.source.position > p);
                    } else {
                        assert!(frame.source.position.abs_diff(pos) < Duration::from_millis(150));
                    }
                    previous = Some(frame.source.position);
                }
                if hz != 0 {
                    let mut non_silent = false;
                    for _ in 0..12 {
                        let s = d.audio(pos).unwrap().unwrap();
                        assert_eq!(s.packet.rate, hz);
                        assert!(s.position >= pos);
                        non_silent |= s.packet.frames.iter().any(|v| v[0].abs() > 0.0001);
                    }
                    assert!(non_silent);
                }
            }
            d.seek(d.duration.saturating_sub(Duration::from_millis(250))).unwrap();
            let mut last = None;
            while let Some(frame) = d.video().unwrap() {
                last = Some(frame.source.position);
            }
            assert!(d.duration.abs_diff(last.unwrap()) < Duration::from_millis(150));
            assert!(d.video().unwrap().is_none());
            d.seek(Duration::ZERO).unwrap();
            assert!(d.video().unwrap().unwrap().source.position < Duration::from_millis(100));
        }
        // Optional additional container/codec fixtures for desktop playback checks.
        for (file, transfer, pixel) in [
            ("pq-10bit.mkv", Transfer::Pq, PixelFormat::P010),
            ("hlg-10bit.mkv", Transfer::Hlg, PixelFormat::P010),
            ("sdr-10bit.mkv", Transfer::Sdr, PixelFormat::P010),
            ("pq-av1.mkv", Transfer::Pq, PixelFormat::P010),
            ("hdr10plus.mkv", Transfer::Pq, PixelFormat::P010),
            ("profile5.mkv", Transfer::Pq, PixelFormat::P010),
            ("profile5-active.mkv", Transfer::Pq, PixelFormat::P010),
            ("profile8.mkv", Transfer::Pq, PixelFormat::P010),
            ("profile84.mkv", Transfer::Hlg, PixelFormat::P010),
            ("fel_orig.mkv", Transfer::Pq, PixelFormat::P010),
            ("vp9-opus.webm", Transfer::Sdr, PixelFormat::Nv12),
        ] {
            let path = root.join(file);
            if !path.is_file() {
                continue;
            }
            let mut d = Decoder::open(&path).unwrap();
            d.seek(Duration::ZERO).unwrap();
            let frame = d.video().unwrap().unwrap();
            assert_eq!(frame.format.transfer, transfer);
            assert_eq!(frame.format.pixel, pixel);
            if frame.format.is_hdr() {
                assert_eq!(frame.source.info.color.primaries, 9);
                assert_eq!(frame.source.info.color.matrix, 4);
                assert_eq!(frame.source.info.bytes, frame.format.width * frame.format.height * 3);
            }
            if file.starts_with("profile") || file == "fel_orig.mkv" {
                assert_ne!(frame.source.info.color.metadata & ColorInfo::DOLBY_VISION, 0);
                assert_eq!(!frame.source.info.dovi.is_null(), file.starts_with("profile5"));
            }
            if file == "hdr10plus.mkv" {
                let color = frame.source.info.color;
                assert_eq!(color.metadata & ColorInfo::HDR10_PLUS, 1);
                assert_eq!((color.max_cll, color.mastering_peak, color.scene_peak), (1200, 1000, 4000));
                let next = (0..8).map(|_| d.video().unwrap().unwrap()).last().unwrap();
                assert_eq!(next.format, frame.format);
                assert_eq!(next.source.info.color.scene_peak, 800);
            }
            if !d.audio {
                continue;
            }
            let pcm = (0..8).find_map(|_| d.audio(Duration::ZERO).unwrap()).unwrap();
            assert_eq!(pcm.packet.rate, 48000);
            assert!(!pcm.packet.frames.is_empty());
        }
        assert!(Decoder::open(&root.join("invalid.mp4")).is_err());
    }

    #[test]
    #[ignore = "Requires D3D12VA and video fixtures including profile5-bars.mkv"]
    fn damaged_profile5_recovers_at_frame_or_keyframe() {
        use crate::gpu::Gpu;
        use windows::Win32::Foundation::HWND;
        let root = media_dir();
        let gpu = Gpu::new(HWND::default()).unwrap();
        let source = std::fs::read(root.join("profile5-bars.mkv")).unwrap();
        let headers: Vec<_> = source
            .windows(7)
            .enumerate()
            .filter_map(|(i, bytes)| (bytes == [0, 0, 0, 255, 0x7c, 1, 0x19]).then_some(i + 4))
            .collect();
        assert_eq!(headers.len(), 264);
        for count in [1, 3, 259] {
            // Replace type 62 with an unrecognized HEVC NAL type. Leave
            // the coded picture, sizes, timestamps and all other RPUs intact.
            let mut data = source.clone();
            for &offset in &headers[5..5 + count] {
                data[offset] = 0x7e;
            }
            let path = crate::storage::root().join(format!("damaged-p5-{}-{count}.mkv", std::process::id()));
            std::fs::write(&path, data).unwrap();
            for hw in [false, true] {
                let mut d = Decoder::open(&path).unwrap();
                if hw {
                    assert!(d.enable_d3d12(&gpu.decode_device()).unwrap());
                }
                d.seek(Duration::ZERO).unwrap();
                let mut previous = Duration::ZERO;
                for _ in 0..5 {
                    let good = d.video().unwrap().unwrap();
                    assert!(good.pixels.dovi.is_some());
                    previous = good.source.position;
                }
                if count > 3 {
                    assert!(d.video().is_err(), "unbounded error suppression");
                    continue;
                }
                let recovered = d.video().unwrap().unwrap();
                let stats = recovered.pixels.decode;
                eprintln!("missing={count} hw={hw}, next={:?}, {stats:?}", recovered.source.position);
                assert!(recovered.pixels.dovi.is_some() && stats.discontinuity);
                assert_eq!(stats.skipped, count as u32);
                assert_eq!(stats.resets, u32::from(count == 3));
                assert_eq!(stats.fallback, count == 3 && hw);
                assert!(recovered.source.position > previous + d.period);
                let next = d.video().unwrap().unwrap();
                assert!(!next.pixels.decode.discontinuity);
                assert!(next.source.position > recovered.source.position);
                d.seek(Duration::ZERO).unwrap();
                assert_eq!(d.video().unwrap().unwrap().source.position, Duration::ZERO);
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    #[ignore = "Requires D3D12VA H.264 and HALCYON_MEDIA_TEST_DIR fixtures"]
    fn delayed_render_device_switches_at_the_next_file_seek() {
        use crate::gpu::Gpu;
        use windows::Win32::Foundation::HWND;
        let path = media_dir().join("sample-48k.mp4");
        let decoder = Decoder::open(&path).unwrap();
        let gpu = Gpu::new(HWND::default()).unwrap();
        let feed = Feed::for_file(None);
        let (_send, commands) = mpsc::channel();
        let mut session = Session {
            awaiting_device: true,
            decoder,
            feed: &feed,
            sync: &Arc::new(AvSync::default()),
            status: &Mutex::new(Status::default()),
            commands: &commands,
            sequence: 0,
            source_hdr: None,
            speed: 100,
        };
        let start = Instant::now();
        let Preroll::Continue((Some(first), Some(second))) = session.preroll(Duration::ZERO).unwrap() else { panic!() };
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(session.awaiting_device && first.pixels.surface.is_none());
        assert!(first.source.position < second.source.position);
        session.sequence = 2;
        // Arrive after the former 1.5 s deadline. Do not flush current playback.
        thread::sleep(Duration::from_millis(1600).saturating_sub(start.elapsed()));
        feed.share_decoder_device(&gpu);
        let third = session.next_video().unwrap().unwrap();
        assert!(third.pixels.surface.is_none() && third.source.position > second.source.position);
        let target = session.decoder.duration / 2;
        let Preroll::Continue((Some(at), Some(next))) = session.preroll(target).unwrap() else { panic!() };
        assert!(!session.awaiting_device && at.pixels.surface.is_some() && next.pixels.surface.is_some());
        assert!(at.source.position.abs_diff(target) <= session.decoder.period);
        assert!(next.source.position > at.source.position);
        let audio = session.decoder.audio(target).unwrap().unwrap();
        assert!(audio.position >= target);
    }

    #[test]
    #[ignore = "Requires D3D12VA H.264, HEVC and AV1 plus HDR fixtures"]
    fn d3d12_decoder_matches_software() {
        use crate::{gpu::Gpu, settings::WhiteBalance};
        use windows::Win32::Foundation::HWND;
        let root = media_dir();
        let gpu = Gpu::new(HWND::default()).unwrap();
        for file in [
            "pq-10bit.mkv",
            "hlg-10bit.mkv",
            "hdr10plus.mkv",
            "profile5-bars.mkv",
            "pq-av1.mkv",
            "pq-4k.mp4",
            "sample-48k.mp4",
        ] {
            let mut cpu = Decoder::open(&root.join(file)).unwrap();
            let mut hw = Decoder::open(&root.join(file)).unwrap();
            assert!(hw.enable_d3d12(&gpu.decode_device()).unwrap(), "{file}");
            hw.detect_cuts = true;
            for (i, ms) in [0, 140, 0].into_iter().enumerate() {
                let mode = if i == 1 { WhiteBalance::Smart } else { WhiteBalance::Off };
                let read = |d: &mut Decoder, is_gpu| {
                    d.seek(Duration::from_millis(ms)).unwrap();
                    let sample = d.video().unwrap().unwrap();
                    assert_eq!(sample.pixels.surface.is_some(), is_gpu, "{file} codec fallback");
                    assert_eq!(sample.pixels.bytes.is_empty(), is_gpu);
                    let format = sample.format;
                    let color = sample.pixels.color;
                    let pts = sample.source.position;
                    let grid = if let Some(surface) = &sample.pixels.surface {
                        surface.luma.clone()
                    } else {
                        let mut grid = Vec::new();
                        let bytes = if format.pixel == PixelFormat::P010 { 2 } else { 1 };
                        for y in (8..format.height).step_by(24) {
                            for x in (8..format.width).step_by(24) {
                                grid.push(sample.pixels.bytes[((y * format.width + x + 1) * bytes - 1) as usize]);
                            }
                        }
                        grid
                    };
                    gpu.set_format(format).unwrap();
                    let tex = gpu
                        .upload_balanced(
                            &CaptureFrame {
                                file_release: None,
                                format,
                                sequence: 1,
                                pts,
                                arrival: Instant::now(),
                                copy_time: Duration::ZERO,
                                pixels: Arc::new(sample.pixels),
                            },
                            true,
                            mode,
                            1.0,
                        )
                        .unwrap()
                        .unwrap();
                    let row = if format.is_hdr() {
                        gpu.read_hdr_row(&tex, format.width, true, 0)
                    } else {
                        gpu.read_sdr_row(&tex, format.width)
                    };
                    (format, color, pts, row, grid)
                };
                let (f, c, t, a, grid) = read(&mut cpu, false);
                let (g, d, u, b, decoded) = read(&mut hw, true);
                assert!(!grid.is_empty() && grid == decoded, "{file} seek={ms} scene grid mismatch");
                assert_eq!((f, c, t), (g, d, u), "{file} metadata or seek");
                let (bits, mask) = if f.is_hdr() { (10, 1023u32) } else { (8, 255u32) };
                let diff = a
                    .iter()
                    .zip(&b)
                    .flat_map(|(x, y)| [0, bits, 2 * bits].map(|s| ((x >> s) & mask).abs_diff((y >> s) & mask)))
                    .max()
                    .unwrap();
                eprintln!("{file} seek={ms} max difference={diff}");
                assert!(diff <= 2, "{file} difference {diff}");
            }
        }
    }

    #[test]
    #[ignore = "Requires a GPU and HDR fixtures"]
    fn dolby_vision_profile5_matches_reference() {
        use crate::gpu::Gpu;
        use windows::Win32::Foundation::HWND;
        let root = media_dir();
        if !root.join("p5-bars-gbr.yuv").exists() {
            return;
        }
        let mut d = Decoder::open(&root.join("profile5-bars.mkv")).unwrap();
        d.seek(Duration::ZERO).unwrap();
        let sample = d.video().unwrap().unwrap();
        let format = sample.format;
        let info = &sample.source.info;
        let mut pixels = BufferPool::default().buffer(format.byte_len());
        pixels.color = info.color;
        pixels.dovi = Some(Box::new(unsafe { info.dovi.as_ref() }.unwrap().clone()));
        pixels.bytes.copy_from_slice(unsafe { std::slice::from_raw_parts(info.data, format.byte_len()) });
        let gpu = Gpu::new(HWND::default()).unwrap();
        gpu.set_format(format).unwrap();
        let texture = gpu
            .upload(
                &CaptureFrame {
                    file_release: None,
                    format,
                    sequence: 1,
                    pts: Duration::ZERO,
                    arrival: Instant::now(),
                    copy_time: Duration::ZERO,
                    pixels: Arc::new(pixels),
                },
                false,
            )
            .unwrap()
            .unwrap();
        let row = gpu.read_hdr_row(&texture, format.width, true, 0);
        // FFmpeg libplacebo, full-range GBRP10 PQ, no dithering or tone mapping.
        // Compare interiors of bars, away from chroma reconstruction edges.
        let reference = std::fs::read(root.join("p5-bars-gbr.yuv")).unwrap();
        let plane = format.width as usize * format.height as usize;
        assert_eq!(reference.len(), plane * 6);
        for x in (32..row.len()).step_by(64) {
            let expected = [2, 0, 1].map(|p| {
                let i = (plane * p + x) * 2;
                u16::from_le_bytes([reference[i], reference[i + 1]]) as u32
            });
            let actual = [0, 10, 20].map(|shift| row[x] >> shift & 1023u32);
            println!("Profile 5 x={x} reference={expected:?} actual={actual:?}");
            for (value, target) in actual.into_iter().zip(expected) {
                assert!(value.abs_diff(target) <= 2, "Profile 5 x={x} {value} vs {target}");
            }
        }
    }
}
