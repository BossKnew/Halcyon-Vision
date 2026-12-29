use super::*;
use crate::file_playback;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
use std::{
    fs::File,
    io::{Read, Write},
    os::windows::io::FromRawHandle,
    process::{ChildStdin, Stdio},
    time::Instant,
};
use windows::Win32::{
    Foundation::ERROR_PIPE_CONNECTED,
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_OUTBOUND},
    System::Pipes::*,
};

pub(super) struct Session {
    pub config: Config,
    pub size: [u32; 2],
    pub rate: Rate,
    pub enc: codec::EncoderDevice,
    pub path: PathBuf,
    pub ceiling: u64,
}
type Samples = Vec<[f32; 2]>;
struct PcmPipe {
    file: File,
    name: String,
}

impl PcmPipe {
    fn new() -> io::Result<Self> {
        let name = format!(r"\\.\pipe\HalcyonPCM-{}-{}", std::process::id(), audio::qpc_now());
        let path = wide(&name);
        let h = unsafe {
            CreateNamedPipeW(
                PCWSTR(path.as_ptr()),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                512 * 1024,
                0,
                0,
                None,
            )
        };
        if h.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { file: unsafe { File::from_raw_handle(h.0) }, name })
    }
    fn write(mut self, rx: impl Iterator<Item = Samples>) -> io::Result<()> {
        let h = HANDLE(self.file.as_raw_handle());
        let start = Instant::now();
        while let Err(e) = unsafe { ConnectNamedPipe(h, None) } {
            if e.code() == ERROR_PIPE_CONNECTED.to_hresult() {
                break;
            }
            if start.elapsed() > Duration::from_secs(8) {
                return Err(e.into());
            }
            thread::sleep(Duration::from_millis(5));
        }
        unsafe { SetNamedPipeHandleState(h, Some(&PIPE_WAIT), None, None) }?;
        for chunk in rx {
            let bytes = unsafe {
                std::slice::from_raw_parts(chunk.as_ptr().cast::<u8>(), std::mem::size_of_val(chunk.as_slice()))
            };
            self.file.write_all(bytes)?;
        }
        unsafe { FlushFileBuffers(h) }?;
        Ok(())
    }
}

// Audio and video share the same QPC origin. Index samples absolutely to avoid
// drift even when consecutive CFR frames contain different sample counts.
struct Timeline {
    rx: Receiver<Packet>,
    pending: Option<Packet>,
}
impl Timeline {
    fn render(&mut self, start: f64, rate: Rate, i: u64, lost: bool) -> Samples {
        let index = |i: u64| (i as u128 * audio::SAMPLE_RATE as u128 * rate.den as u128 / rate.num as u128) as i64;
        let (a, b) = (index(i), index(i + 1));
        let mut out = vec![[0., 0.]; (b - a) as usize];
        loop {
            let Some(p) = self.pending.take().or_else(|| self.rx.try_recv().ok()) else { break };
            let at = ((p.time - start) * audio::SAMPLE_RATE as f64).round() as i64;
            let end = at + p.frames.len() as i64;
            if !lost && at < b && end > a {
                let (from, to) = (a.max(at), b.min(end));
                out[(from - a) as usize..(to - a) as usize]
                    .copy_from_slice(&p.frames[(from - at) as usize..(to - at) as usize]);
            }
            if end > b {
                self.pending = Some(p);
                break;
            }
        }
        out
    }
}

extern "C" fn notify(state: *mut c_void, part: u32, frames: u64) {
    // The mux thread owns a strong reference until hal_ff_record returns.
    let p = unsafe { &*state.cast::<Progress>() };
    p.written.store(frames, Relaxed);
    p.part.store(part, Relaxed);
}

impl Session {
    pub fn run(
        &self,
        p: Arc<Progress>,
        pcm: Option<Receiver<Packet>>,
        mut read: impl FnMut(&mut [u8]) -> i64,
    ) -> Result<(), String> {
        let len = self.size[0] as usize * self.size[1] as usize * 3 / 2;
        let mut last = vec![0; len];
        let mut next = vec![0; len];
        let frequency = audio::qpc_frequency();
        let wait = Instant::now();
        // Do not start the clock on stale frames queued during an encoder probe.
        let start = loop {
            if p.stopping() {
                return Ok(());
            }
            if wait.elapsed() > Duration::from_secs(10) {
                return Err("No video frame".into());
            }
            let q = read(&mut last);
            if q < 0 {
                return Err("GPU readback".into());
            }
            if q > 0 && audio::qpc_now().saturating_sub(q as u64) < frequency / 4 {
                break q as u64;
            }
            if q == 0 {
                thread::sleep(Duration::from_millis(1))
            }
        };
        p.start.store(start, Relaxed);
        let mut future = 0;
        let mut disk = Instant::now();
        // The PCM demuxer can read several video ticks' worth of audio
        // before accepting a second picture (especially at 120+ fps). Keep
        // the two pipes independent, with identical start and stop cutoffs.
        let audio = pcm.map(|rx| {
            let mut timeline = Timeline { rx, pending: None };
            let progress = p.clone();
            let rate = self.rate;
            (0u64..).map_while(move |i| {
                let tick = |n| start + (rate.time(n).as_nanos() * frequency as u128 / 1_000_000_000) as u64;
                let until = tick(i + 1) + frequency / 100;
                while !progress.stopping() && audio::qpc_now() < until {
                    thread::sleep(Duration::from_millis(1));
                }
                if progress.stopping() && tick(i) >= progress.end.load(Relaxed) {
                    return None;
                }
                Some(timeline.render(start as f64 / frequency as f64, rate, i, progress.lost.load(Relaxed)))
            })
        });
        self.stream(p.clone(), audio, |video| {
            let mut count = 0;
            loop {
                let due = start + (self.rate.time(count).as_nanos() * frequency as u128 / 1_000_000_000) as u64;
                let now = audio::qpc_now();
                p.heartbeat.store(now, Relaxed);
                if p.stopping() && due >= p.end.load(Relaxed) {
                    break;
                }
                if disk.elapsed() >= Duration::from_millis(500) {
                    if free(&self.config.dir).map_err(|e| e.to_string())? < MIN_FREE {
                        p.low.store(true, Relaxed);
                        break;
                    }
                    disk = Instant::now();
                }
                if now > due + frequency * 3 {
                    p.slow.store(true, Relaxed);
                    break;
                }
                // Keep draining the GPU ring even if the requested CFR is slower.
                // Exactly one future frame is retained for the next sample.
                let lost = p.lost.load(Relaxed);
                loop {
                    if future == 0 {
                        let q = read(&mut next);
                        if q < 0 {
                            return Err("GPU readback".into());
                        }
                        if q == 0 {
                            break;
                        }
                        future = q as u64;
                    }
                    if future > due {
                        break;
                    }
                    if !lost {
                        std::mem::swap(&mut last, &mut next)
                    }
                    future = 0;
                }
                if now < due + frequency / 50 {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                video.write_all(&last).map_err(|e| e.to_string())?;
                count += 1;
            }
            p.stop();
            Ok(count)
        })
    }
    fn stream(
        &self,
        p: Arc<Progress>,
        sound: Option<impl Iterator<Item = Samples> + Send + 'static>,
        feed: impl FnOnce(&mut ChildStdin) -> Result<u64, String>,
    ) -> Result<(), String> {
        let Self { config: c, size: [w, h], rate, enc, .. } = self;
        if !c.container.recording_codecs().any(|codec| codec == c.codec)
            || enc.engine.name(c.codec).is_none()
            || (sound.is_some()
                && (!c.container.supports_audio(c.audio)
                    || !matches!(c.hz, 44100 | 48000)
                    || (c.audio == Audio::Opus && c.hz != 48000)))
        {
            return Err("Unsupported recording format".into());
        }
        let pipe = sound.is_some().then(PcmPipe::new).transpose().map_err(|e| e.to_string())?;
        let mut cmd = enc.command();
        cmd.args([
            "-thread_queue_size",
            "8",
            "-probesize",
            "32",
            "-analyzeduration",
            "1",
            "-f",
            "rawvideo",
            "-pixel_format",
            "nv12",
            "-video_size",
            &format!("{w}x{h}"),
            "-framerate",
            &format!("{}/{}", rate.num, rate.den),
            "-i",
            "pipe:0",
        ]);
        if let Some(a) = &pipe {
            cmd.args([
                "-thread_queue_size",
                "128",
                "-probesize",
                "32",
                "-analyzeduration",
                "1",
                "-f",
                "f32le",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-i",
                &a.name,
                "-map",
                "0:v:0",
                "-map",
                "1:a:0",
                "-c:a",
                if c.audio == Audio::Aac { "aac" } else { "libopus" },
                "-b:a",
                "192k",
                "-ar",
                &c.hz.to_string(),
            ]);
        } else {
            cmd.args(["-map", "0:v:0", "-an"]);
        }
        enc.engine.configure_live(&mut cmd, c.codec, c.mbps, *rate)?;
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
        let mut video = child.stdin.take().unwrap();
        let out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let log = thread::spawn(move || {
            let mut tail = Vec::new();
            let mut buf = [0; 4096];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&buf[..n]);
                tail.drain(..tail.len().saturating_sub(4096));
            }
            String::from_utf8_lossy(&tail).trim().to_string()
        });
        let writer = pipe.zip(sound).map(|(pipe, rx)| thread::spawn(move || pipe.write(rx)));
        let (status, path, kind, ceiling, rate) = (p.clone(), wide(&self.path), c.container, self.ceiling, *rate);
        let mux = thread::spawn(move || {
            let result = file_playback::mux_recording(|f| unsafe {
                f(
                    out.as_raw_handle(),
                    path.as_ptr(),
                    kind as u32,
                    ceiling,
                    rate.num as i32,
                    rate.den as i32,
                    notify,
                    Arc::as_ptr(&status).cast_mut().cast(),
                )
            });
            if result.is_err() {
                status.stop();
                status.heartbeat.store(0, Relaxed)
            }
            result
        });
        let watch = p.clone();
        p.heartbeat.store(audio::qpc_now(), Relaxed);
        let guard = thread::spawn(move || {
            while let Ok(None) = child.try_wait() {
                if audio::qpc_now().saturating_sub(watch.heartbeat.load(Relaxed)) > audio::qpc_frequency() * 15 {
                    let _ = child.kill();
                    break;
                }
                thread::sleep(Duration::from_millis(25))
            }
            child.wait()
        });
        let result = feed(&mut video);
        p.stop();
        drop(video);
        let write = writer.map(|w| w.join().unwrap()).transpose();
        let exit = guard.join().unwrap().map_err(|e| e.to_string())?;
        let log = log.join().unwrap_or_default();
        let saved = mux.join().unwrap();
        if free(&c.dir).is_ok_and(|v| v < MIN_FREE) {
            p.low.store(true, Relaxed)
        }
        if !exit.success() || saved.is_err() {
            return Err(format!("FFmpeg {exit} · {log} · {}", saved.err().unwrap_or_default()));
        }
        write.map_err(|e| e.to_string())?;
        let expected = result?;
        if expected != p.written.load(Relaxed) {
            return Err(format!("Frame count mismatch ({expected})"));
        }
        Ok(())
    }
}
