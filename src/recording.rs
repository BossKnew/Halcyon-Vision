//! Live recording. A recording owns its clock and encoded format for the entire
//! session, independently of HDMI renegotiation and of the presentation rate.
use crate::{
    audio::{self, AvSync, Packet},
    gpu::Gpu,
    pipeline::{Command, Worker},
    settings::{DedupMode, Settings, Upscaler},
    storage,
    video::{Rate, VideoFormat},
    wide,
};
pub(crate) mod codec;
use codec::{Audio, Codec, Container, Encoder, EncoderProbe};
use std::{
    ffi::c_void,
    fs, io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, GetDiskFreeSpaceExW, GetVolumeInformationByHandleW},
        System::SystemInformation::GetLocalTime,
    },
    core::PCWSTR,
};
mod encode;

pub(crate) fn short_size([w, h]: [u32; 2], short: Option<u32>) -> [u32; 2] {
    let Some(short) = short else { return [w, h] };
    let source = u64::from(w.min(h).max(1));
    let long = u64::from(w.max(h)) * u64::from(short);
    let long = ((long + source) / (source * 2) * 2) as u32;
    if w >= h { [long, short] } else { [short, long] }
}

const INI: &str = "recording.ini";
pub(crate) const MIN_FREE: u64 = 1_000_000_000;
pub(crate) const SIZES: [Option<u32>; 4] = [None, Some(1080), Some(1440), Some(2160)];
pub(crate) const RATES: [Option<Rate>; 6] = [
    None,
    Some(Rate { num: 30000, den: 1001 }),
    Some(Rate { num: 30, den: 1 }),
    Some(Rate::FPS_5994),
    Some(Rate::FPS_60),
    Some(Rate::FPS_120),
];
pub(crate) const AUDIO: [Audio; 2] = [Audio::Aac, Audio::Opus];

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub dir: PathBuf,
    pub short: Option<u32>,
    pub fps: Option<Rate>,
    pub mbps: f64,
    pub encoder: Option<Encoder>,
    pub codec: Codec,
    pub container: Container,
    pub sound: bool,
    pub audio: Audio,
    pub hz: u32,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            dir: storage::root().join("recordings"),
            short: None,
            fps: None,
            mbps: 25.,
            encoder: None,
            codec: Codec::Avc,
            container: Container::Mp4,
            sound: true,
            audio: Audio::Aac,
            hz: 48000,
        }
    }
}
impl Config {
    pub fn normalize(&mut self) {
        if !Codec::LIVE.contains(&self.codec) {
            self.encoder = None;
        }
        if !self.container.recording_codecs().any(|codec| codec == self.codec) {
            self.codec = if self.container == Container::Webm { Codec::Vp9 } else { Codec::Avc }
        }
        if self.encoder.is_some_and(|e| e.name(self.codec).is_none()) {
            self.encoder = None
        }
        if !self.container.supports_audio(self.audio) {
            self.audio = if self.container == Container::Webm { Audio::Opus } else { Audio::Aac }
        }
        if self.audio == Audio::Opus || self.hz != 44100 {
            self.hz = 48000
        }
        if !(0.1..=1000.).contains(&self.mbps) {
            self.mbps = 25.
        }
    }
    pub fn load() -> Self {
        let mut p = Self::default();
        let Ok(text) = fs::read_to_string(storage::data().join(INI)) else { return p };
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            let i = v.parse().unwrap_or(usize::MAX);
            match k {
                "path" if Path::new(v).is_absolute() && !v.contains('\0') => p.dir = v.into(),
                "short" => p.short = SIZES.into_iter().flatten().find(|&s| s as usize == i),
                "fps" => p.fps = RATES.get(i).copied().flatten(),
                "mbps" => p.mbps = v.parse().unwrap_or(25.),
                "encoder" => p.encoder = Encoder::ALL.get(i).copied(),
                "codec" => p.codec = Codec::ALL.get(i).copied().unwrap_or(Codec::Avc),
                "format" => p.container = Container::ALL.get(i).copied().unwrap_or(Container::Mp4),
                "sound" => p.sound = v != "0",
                "audio" => p.audio = AUDIO.get(i).copied().unwrap_or(Audio::Aac),
                "hz" => p.hz = v.parse().unwrap_or(48000),
                _ => {}
            }
        }
        p.normalize();
        p
    }
    pub fn save(&self) -> io::Result<()> {
        storage::save(
            INI,
            &format!(
                "path={}\nshort={}\nfps={}\nmbps={}\nencoder={}\ncodec={}\nformat={}\nsound={}\naudio={}\nhz={}\n",
                self.dir.display(),
                self.short.unwrap_or_default(),
                RATES.iter().position(|r| *r == self.fps).unwrap_or(0),
                self.mbps,
                self.encoder.map_or("auto".into(), |e| (e as usize).to_string()),
                self.codec as usize,
                self.container as usize,
                self.sound as u8,
                self.audio as usize,
                self.hz
            ),
        )
    }
    pub fn probe(&self, size: [u32; 2], rate: Rate, devices: u32) -> EncoderProbe {
        EncoderProbe { codec: self.codec, size, rate, mbps: self.mbps, devices }
    }
    pub fn output(&self, f: VideoFormat, settings: Settings, screen: [u32; 2], target: f64) -> ([u32; 2], Rate) {
        let s = settings.for_signal(f.is_hdr());
        let mut size = [f.width, f.height];
        if self.short.is_none() && s.video.upscaler != Upscaler::Off && !screen.contains(&0) {
            let scale = (screen[0] as f64 / f.width as f64).min(screen[1] as f64 / f.height as f64);
            size = size.map(|d| (d as f64 * scale).round() as u32);
        }
        let size = short_size(size, self.short).map(|n| n.next_multiple_of(2));
        let rate = self.fps.unwrap_or_else(|| {
            let factor = if s.generation_enabled { s.selected_multiplier() } else { 1 };
            let mode = s.dedup.for_rate(f.rate);
            let stride = mode.stride().unwrap_or_else(|| {
                if mode == DedupMode::Auto && target > 0. {
                    (f.rate.fps() * factor as f64 / target).round().clamp(1., 8.) as u32
                } else {
                    1
                }
            });
            Rate::ratio(f.rate.num.saturating_mul(factor), f.rate.den.saturating_mul(stride)).unwrap_or(f.rate)
        });
        (size, rate)
    }
}

pub(crate) fn free(dir: &Path) -> io::Result<u64> {
    let path = wide(&dir.join(""));
    let mut bytes = 0;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut bytes), None, None) }?;
    Ok(bytes)
}
pub(crate) fn fat32(dir: &Path) -> bool {
    // Query the directory handle so volume mount points and directory links work too.
    let Some(parent) = dir.ancestors().find(|p| p.is_dir()) else { return false };
    filesystem(parent).is_ok_and(|name| name.eq_ignore_ascii_case("FAT32"))
}
fn filesystem(parent: &Path) -> io::Result<String> {
    let file = fs::OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(parent)?;
    let mut name = [0u16; 64];
    unsafe { GetVolumeInformationByHandleW(HANDLE(file.as_raw_handle()), None, None, None, None, Some(&mut name)) }?;
    Ok(String::from_utf16_lossy(name.split(|&c| c == 0).next().unwrap_or_default()))
}
fn stem(dir: &Path) -> PathBuf {
    let t = unsafe { GetLocalTime() };
    dir.join(format!(
        "Halcyon_{:04}-{:02}-{:02}_{:02}{:02}{:02}_{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    ))
}

pub(crate) fn pending(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let Ok(entries) = dir.read_dir() else { return vec![] };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|f| f.is_file()))
        .filter_map(|e| {
            let name = e.file_name();
            let (prefix, ext) = name.to_str()?.split_once(".partial.")?;
            if !prefix.starts_with("Halcyon_") || !Container::ALL.iter().any(|c| c.extension() == ext) {
                return None;
            }
            let output = dir.join(format!("{prefix}_recovered.{ext}"));
            (!output.exists()).then(|| (e.path(), output))
        })
        .collect()
}
pub(crate) fn repair(dir: &Path) -> Result<usize, String> {
    let mut count = 0;
    let mut failure = None;
    for (source, output) in pending(dir) {
        match repair_one(dir, &source, &output) {
            Ok(()) => count += 1,
            Err(e) => {
                // A recording cut short before its header was written should
                // not block recovery of other sessions in the same folder.
                failure.get_or_insert_with(|| format!("{}\n{e}", source.display()));
            }
        }
    }
    failure.map_or(Ok(count), Err)
}
fn repair_one(dir: &Path, source: &Path, output: &Path) -> Result<(), String> {
    let ext = output.extension().unwrap().to_string_lossy();
    let temp = stem(dir).with_extension(format!("recovering.{ext}"));
    if temp.exists() {
        return Err(format!("{} already exists", temp.display()));
    }
    let mut cmd = codec::base_command();
    let result = cmd
        .args([
            "-n",
            "-protocol_whitelist",
            "file",
            "-f",
            if ext == "mp4" || ext == "mov" { "mov" } else { "matroska" },
            "-fflags",
            "+discardcorrupt",
            "-i",
        ])
        .arg(source)
        .args(["-map", "0:v:0", "-map", "0:a:0?", "-c", "copy"])
        .arg(&temp)
        .output()
        .map_err(|e| e.to_string())?;
    let valid = codec::command()
        .stdout(std::process::Stdio::piped())
        .args(["-protocol_whitelist", "file", "-i"])
        .arg(&temp)
        .args(["-map", "0:v:0", "-frames:v", "1", "-f", "framecrc", "-"])
        .output()
        .is_ok_and(|o| {
            o.status.success() && o.stdout.split(|&b| b == b'\n').any(|l| l.first().is_some_and(u8::is_ascii_digit))
        });
    if !valid {
        return Err(String::from_utf8_lossy(&result.stderr).into_owned());
    }
    // Never overwrite another recovery or touch the source.
    unsafe {
        windows::Win32::Storage::FileSystem::MoveFileW(PCWSTR(wide(&temp).as_ptr()), PCWSTR(wide(output).as_ptr()))
    }
    .map_err(|e| e.to_string())
}

unsafe extern "C" {
    fn hal_record_start(g: *mut c_void, w: u32, h: u32) -> *mut c_void;
    fn hal_record_stop(g: *mut c_void);
    fn hal_record_read(tap: *mut c_void, data: *mut u8, len: usize) -> i64;
    fn hal_record_free(tap: *mut c_void);
}
struct Tap(*mut c_void);
// Owns one shared_ptr, moved to exactly one reader. The renderer owns another
// reference and releases it only after its outstanding fence submissions.
unsafe impl Send for Tap {}
impl Drop for Tap {
    fn drop(&mut self) {
        unsafe { hal_record_free(self.0) }
    }
}
pub(crate) struct Attach {
    size: [u32; 2],
    tx: SyncSender<Result<Tap, String>>,
}
pub(crate) fn attach(gpu: &Gpu, request: Option<Attach>) {
    if let Some(Attach { size: [w, h], tx }) = request {
        let p = unsafe { hal_record_start(gpu.handle(), w, h) };
        let result = if p.is_null() { Err("GPU recording initialization failed".into()) } else { Ok(Tap(p)) };
        if tx.send(result).is_err() {
            unsafe { hal_record_stop(gpu.handle()) }
        }
    } else {
        unsafe { hal_record_stop(gpu.handle()) }
    }
}

#[derive(Default)]
pub(crate) struct Progress {
    start: AtomicU64,
    end: AtomicU64,
    stop: AtomicBool,
    pub lost: AtomicBool,
    pub low: AtomicBool,
    pub part: AtomicU32,
    encoder: AtomicU32,
    written: AtomicU64,
    heartbeat: AtomicU64,
    pub slow: AtomicBool,
}
impl Progress {
    pub fn encoder(&self) -> Option<Encoder> {
        Encoder::preferred(self.encoder.load(Relaxed))
    }
    pub fn duration(&self) -> Option<u64> {
        let start = self.start.load(Relaxed);
        let end = self.end.load(Relaxed);
        (start != 0)
            .then(|| (if end == 0 { audio::qpc_now() } else { end }).saturating_sub(start) / audio::qpc_frequency())
    }
    pub fn stopping(&self) -> bool {
        self.stop.load(Relaxed)
    }
    pub fn stop(&self) {
        let _ = self.end.compare_exchange(0, audio::qpc_now(), Relaxed, Relaxed);
        self.stop.store(true, Relaxed);
    }
}

pub(crate) struct Job {
    audio: Option<Arc<AvSync>>,
    pub status: Arc<Progress>,
    handle: Option<JoinHandle<Result<(), String>>>,
}
impl Job {
    pub fn start(
        worker: &Worker,
        config: Config,
        size: [u32; 2],
        rate: Rate,
        audio: Option<Arc<AvSync>>,
        split: bool,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let audio = audio.filter(|_| config.sound);
        let pcm = audio.as_ref().map(|sync| {
            let (tx, rx) = mpsc::sync_channel(256);
            *sync.recorder.lock().unwrap() = Some(tx);
            rx
        });
        let status = Arc::new(Progress::default());
        let progress = status.clone();
        worker.send(Command::Record(Some(Attach { size, tx })));
        let handle = thread::spawn(move || {
            let tap = rx.recv_timeout(Duration::from_secs(15)).map_err(|e| e.to_string())??;
            // Recheck with the actual opening dimensions, even if the
            // settings dialog was never opened or an adapter was removed.
            let adapters = crate::gpu::adapters();
            let probe = config.probe(size, rate, EncoderProbe::devices(&adapters));
            let enc = config
                .encoder
                .into_iter()
                .chain(Encoder::PREFERRED.into_iter().filter(|e| Some(*e) != config.encoder))
                .take_while(|_| !progress.stopping())
                .find_map(|e| probe.select(e, &adapters));
            if progress.stopping() {
                return Ok(());
            }
            let enc = enc.ok_or("No compatible video encoder")?;
            progress.encoder.store(enc.engine.bit(), Relaxed);
            let path = stem(&config.dir);
            let session =
                encode::Session { config, size, rate, enc, path, ceiling: if split { u32::MAX.into() } else { 0 } };
            session.run(progress, pcm, move |buf| unsafe { hal_record_read(tap.0, buf.as_mut_ptr(), buf.len()) })
        });
        Self { audio, status, handle: Some(handle) }
    }
    pub fn done(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn finish(&mut self) -> Result<(), String> {
        self.status.stop();
        if let Some(sync) = self.audio.take() {
            *sync.recorder.lock().unwrap() = None
        }
        if let Some(thread) = self.handle.take() {
            thread.join().map_err(|_| "Recorder stopped")??
        }
        Ok(())
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}
