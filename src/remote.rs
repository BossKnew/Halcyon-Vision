//! Direct PlayStation Remote Play. Only the console sees the one-time pairing
//! data. The helper never receives an OAuth token, URL or password.
use crate::{
    audio::{self, Packet},
    file_playback::LiveDecoder,
    storage,
    video::{CaptureFrame, Feed, Rate, Signal},
};
use std::{
    fs,
    io::{self, Read, Write},
    net::Ipv4Addr,
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, mpsc::SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HLOCAL, LocalFree},
    Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData},
};
use windows_core::PCWSTR;

pub const BITRATES: [u32; 7] = [0, 5000, 10000, 15000, 20000, 30000, 50000];
const FILE: &str = "playstation.dat";
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub model: usize, // PS5, PS4
    pub host: String,
    pub size: usize, // 1080p .. 360p
    pub fps: usize,  // 60, 30
    pub bitrate: usize,
    pub codec: usize,
    pub pad: usize,
    pub keys: Option<[u8; 32]>,
}

impl Default for Config {
    fn default() -> Self {
        Self { model: 0, host: String::new(), size: 0, fps: 0, bitrate: 0, codec: 0, pad: 1, keys: None }
    }
}

pub fn lan(ip: &str) -> bool {
    ip.parse::<Ipv4Addr>().is_ok_and(|addr| addr.is_private() && !addr.is_broadcast())
}

fn protect(bytes: &mut [u8], encrypt: bool) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_mut_ptr() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if encrypt {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
        .map_err(|_| io::ErrorKind::PermissionDenied)?;
        let data = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = data.to_vec();
        data.fill(0);
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(copy)
    }
}

impl Config {
    pub fn fps_value(&self) -> u32 {
        if self.fps == 0 { 60 } else { 30 }
    }

    fn header(&self) -> String {
        format!("{} {}", 5 - self.model, self.host)
    }

    fn encode(&self) -> Vec<u8> {
        let mut data = vec![
            1,
            self.model as u8,
            self.size as u8,
            self.fps as u8,
            self.bitrate as u8,
            self.codec as u8,
            self.pad as u8,
            self.keys.is_some() as u8,
        ];
        if let Some(keys) = self.keys {
            data.extend_from_slice(&keys);
        }
        data.extend_from_slice(self.host.as_bytes());
        data
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let (
            &[1, model @ 0..=1, size @ 0..=3, fps @ 0..=1, bitrate, codec @ 0..=1, pad @ 0..=3, paired @ 0..=1],
            mut rest,
        ) = data.split_at_checked(8)?
        else {
            return None;
        };
        if bitrate as usize >= BITRATES.len() || (model == 1 && codec != 0) {
            return None;
        }
        let keys = if paired == 1 {
            let (first, next) = rest.split_at_checked(32)?;
            rest = next;
            Some(first.try_into().ok()?)
        } else {
            None
        };
        let host = std::str::from_utf8(rest).ok()?.to_owned();
        if !(host.is_empty() || lan(&host)) {
            return None;
        }
        Some(Self {
            host,
            keys,
            model: model.into(),
            size: size.into(),
            fps: fps.into(),
            bitrate: bitrate.into(),
            codec: codec.into(),
            pad: pad.into(),
        })
    }

    pub fn load() -> io::Result<Self> {
        let path = storage::output(storage::data().join(FILE))?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let bad = io::ErrorKind::InvalidData;
        if fs::metadata(&path)?.len() > 8192 {
            return Err(bad.into());
        }
        let text = fs::read_to_string(path)?;
        if !text.is_ascii() || text.len() % 2 != 0 || text.is_empty() {
            return Err(bad.into());
        }
        let mut encrypted = (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| bad))
            .collect::<Result<Vec<_>, _>>()?;
        let mut bytes = protect(&mut encrypted, false)?;
        let config = Self::decode(&bytes);
        bytes.fill(0);
        config.ok_or_else(|| bad.into())
    }

    pub fn save(&self) -> io::Result<()> {
        let mut bytes = self.encode();
        let encrypted = protect(&mut bytes, true);
        bytes.fill(0);
        storage::save(FILE, &encrypted?.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }
}

// chiaki-ng uses Base64 of a little-endian 64-bit number. Never persist it.
pub fn pairing_id(text: &str) -> Option<u64> {
    if text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse().ok().filter(|&n| n != 0);
    }
    let raw = text.strip_suffix('=')?;
    if raw.len() != 11 {
        return None;
    }
    let mut bits = 0u128;
    for byte in raw.bytes() {
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u128::from(val);
    }
    (bits & 3 == 0 && bits != 0).then_some(((bits >> 2) as u64).swap_bytes())
}

// QSettings encodes binary keys as @ByteArray(...) with C escapes. Only
// accept the two exact 16-byte fields within a single registered host.
fn qt_key(value: &str) -> Option<[u8; 16]> {
    let text = value.trim_matches('"').strip_prefix("@ByteArray(")?.strip_suffix(')')?;
    let mut it = text.bytes().peekable();
    let mut bytes = [0u8; 16];
    for slot in &mut bytes {
        *slot = match it.next()? {
            b'\\' => match it.next()? {
                b'x' => {
                    let mut val = (it.next()? as char).to_digit(16)? as u8;
                    if let Some(n) = it.peek().and_then(|&b| (b as char).to_digit(16)) {
                        it.next();
                        val = val * 16 + n as u8;
                    }
                    val
                }
                b'0' => 0,
                b'a' => 7,
                b'b' => 8,
                b't' => 9,
                b'n' => 10,
                b'v' => 11,
                b'f' => 12,
                b'r' => 13,
                b @ (b'\\' | b'"') => b,
                _ => return None,
            },
            b => b,
        }
    }
    (it.next().is_none() && bytes != [0; 16]).then_some(bytes)
}

#[derive(Default)]
struct Host<'a> {
    name: &'a str,
    target: Option<u32>,
    regist: Option<[u8; 16]>,
    key: Option<[u8; 16]>,
}

fn parse_hosts(text: &str, model: usize) -> Vec<(String, [u8; 32])> {
    let mut hosts = std::collections::BTreeMap::<u16, Host>::new();
    let mut section = false;
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.starts_with('[') {
            section = line == "[registered_hosts]";
            continue;
        }
        if !section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some((index, field)) = key.split_once('\\') else {
            continue;
        };
        let Ok(index @ 1..=128) = index.parse::<u16>() else {
            continue;
        };
        let host = hosts.entry(index).or_default();
        match field {
            "target" => host.target = value.parse().ok(),
            "server_nickname" => host.name = value.trim_matches('"'),
            "rp_regist_key" => host.regist = qt_key(value),
            "rp_key" => host.key = qt_key(value),
            _ => (),
        }
    }
    hosts
        .into_iter()
        .filter_map(|(index, h)| {
            if !matches!((model, h.target?), (0, 1000100) | (1, 1000)) {
                return None;
            }
            let mut keys = [0; 32];
            keys[..16].copy_from_slice(&h.regist?);
            keys[16..].copy_from_slice(&h.key?);
            let name: String = h.name.chars().filter(|c| !c.is_control()).take(28).collect();
            Some((format!("#{index}  {name}"), keys))
        })
        .collect()
}

pub fn import(path: &Path, model: usize) -> io::Result<Vec<(String, [u8; 32])>> {
    let mut data = Vec::new();
    fs::File::open(path)?.take(1_048_577).read_to_end(&mut data)?;
    if data.len() > 1_048_576 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let hosts = parse_hosts(&String::from_utf8_lossy(&data), model);
    data.fill(0);
    Ok(hosts)
}

fn helper() -> io::Result<Child> {
    let dir = crate::storage::runtime("remote");
    Command::new(dir.join("halcyon-remote.exe"))
        .current_dir(storage::data())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

pub struct Pairing {
    child: Child,
    started: Instant,
}

impl Pairing {
    pub fn start(config: &Config, id: u64, pin: &str) -> io::Result<Self> {
        if !lan(&config.host) || pin.len() != 8 || !pin.bytes().all(|b| b.is_ascii_digit()) || id == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut job = Self { child: helper()?, started: Instant::now() };
        writeln!(job.child.stdin.take().unwrap(), "pair {} {id} {pin}", config.header())?;
        Ok(job)
    }

    pub fn poll(&mut self) -> io::Result<Option<[u8; 32]>> {
        let Some(status) = self.child.try_wait()? else {
            if self.started.elapsed() > Duration::from_secs(20) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            return Ok(None);
        };
        if !status.success() {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        let mut keys = [0; 32];
        self.child.stdout.take().unwrap().read_exact(&mut keys)?;
        if keys[..16] == [0; 16] || keys[16..] == [0; 16] {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(keys))
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Stream {
    child: Child,
    reader: Option<JoinHandle<io::Result<()>>>,
    started: Instant,
}

impl Stream {
    pub fn start(config: &Config, pin: &str, feed: Arc<Feed>, audio: SyncSender<Packet>) -> io::Result<Self> {
        let bad = io::ErrorKind::InvalidInput;
        let keys = config.keys.as_ref().ok_or(bad)?;
        if !lan(&config.host) || !(pin.is_empty() || pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit())) {
            return Err(bad.into());
        }
        let mut stream = Self { child: helper()?, reader: None, started: Instant::now() };
        let input = stream.child.stdin.as_mut().unwrap();
        let rate = Rate { num: config.fps_value(), den: 1 };
        let lines = [1080, 720, 540, 360][config.size];
        let pin = if pin.is_empty() { "-" } else { pin };
        writeln!(
            input,
            "stream {} {} {} {} {} {} {pin} timing-v1 loss-v1",
            config.header(),
            4 - config.size,
            rate.num,
            BITRATES[config.bitrate],
            config.codec,
            config.pad
        )?;
        input.write_all(keys)?;
        let output = stream.child.stdout.take().unwrap();
        let runtime = crate::storage::runtime("ffmpeg");
        stream.reader = Some(thread::spawn(move || receive(output, rate, lines, &feed, &audio, &runtime)));
        Ok(stream)
    }

    pub fn finished(&mut self, has_picture: bool) -> Option<i32> {
        if let Ok(Some(status)) = self.child.try_wait() {
            return Some(status.code().unwrap_or(4));
        }
        if !has_picture && self.started.elapsed() > Duration::from_secs(30) {
            return Some(4);
        }
        if self.reader.as_ref().is_some_and(JoinHandle::is_finished) {
            let result = self.reader.take().unwrap().join();
            if !matches!(result, Ok(Ok(()))) {
                return Some(6);
            }
        }
        None
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Closing stdin asks the helper to disconnect. Bound teardown even on
        // a failed handshake so switching sources can never wait on a console.
        self.child.stdin.take();
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(thread) = self.reader.take() {
            let _ = thread.join();
        }
    }
}

const TIMING_BYTES: usize = 16;

#[derive(Clone, Copy, Default)]
struct VideoTiming {
    lost: u32,
    recovered: bool,
    received: u64,
}

impl VideoTiming {
    // A legacy helper ignores the trailing timing-v1 capability on the
    // command line and continues to emit bare uppercase V/H packets.
    fn parse(packet: &[u8], timed: bool, now: u64) -> io::Result<(Self, &[u8])> {
        if !timed {
            return Ok((Self { received: now, ..Default::default() }, packet));
        }
        if packet.len() <= TIMING_BYTES || packet[0] != 1 || packet[1] > 1 || packet[2..4] != [0, 0] {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let received = u64::from_le_bytes(packet[8..16].try_into().unwrap());
        let timing = Self {
            lost: u32::from_le_bytes(packet[4..8].try_into().unwrap()),
            recovered: packet[1] != 0,
            received: if received == 0 || received > now { now } else { received },
        };
        Ok((timing, &packet[TIMING_BYTES..]))
    }
}

#[derive(Default)]
struct StreamClock {
    next: u64,
    previous_qpc: Option<u64>,
    blocked: bool,
}

impl StreamClock {
    fn picture(&mut self, rate: Rate, timing: VideoTiming) -> (u64, bool) {
        // No source PTS is supplied. Pace by nominal picture count, not
        // inter-packet jitter. Recovered means a usable reference was found
        // for THIS picture, independently of previously lost pictures.
        let elapsed = self
            .previous_qpc
            .replace(timing.received)
            .map_or(0., |prior| timing.received.saturating_sub(prior) as f64 / audio::qpc_frequency() as f64);
        let mut missing = u64::from(timing.lost);
        let stall = elapsed >= 0.250;
        if stall {
            // A wait for a new keyframe can omit pictures from the lost
            // count. Avoid counting the same interval twice.
            let skipped = ((elapsed * rate.fps()).round() as u64).saturating_sub(1);
            missing = missing.max(skipped);
        }
        let boundary =
            std::mem::take(&mut self.blocked) || stall || rate.time(missing + 1) > Duration::from_millis(250);
        let sequence = self.next + missing;
        self.next = sequence + 1;
        (sequence, boundary)
    }
}

// Parameter sets (SPS/PPS and HEVC VPS) are delivered separately by chiaki.
// Only inspect packets which produced no decoded picture.
fn contains_picture(bytes: &[u8], hevc: bool) -> bool {
    bytes
        .windows(4)
        .any(|s| s[..3] == [0, 0, 1] && if hevc { (s[3] >> 1) & 63 <= 31 } else { matches!(s[3] & 31, 1..=5) })
}

// Learn only within this process. Threads change when opening a decoder,
// never by modifying an active FFmpeg context or flushing a live stream.
#[derive(Clone, Copy)]
struct DecodeProfile {
    hevc: bool,
    lines: u32,
    fast: bool,
}

static NEXT_THREADS: std::sync::Mutex<[u8; 16]> = std::sync::Mutex::new([0; 16]);

impl DecodeProfile {
    fn index(self) -> usize {
        let size = match self.lines {
            ..=360 => 0,
            361..=540 => 1,
            541..=720 => 2,
            _ => 3,
        };
        8 * self.hevc as usize + 4 * self.fast as usize + size
    }

    fn initial(self) -> u8 {
        match (self.lines, self.hevc, self.fast) {
            (..=540, false, _) | (..=360, _, _) => 1,
            (721.., _, true) | (721.., true, _) | (541.., true, true) => 4,
            _ => 2,
        }
    }

    fn threads(self) -> u8 {
        let last = NEXT_THREADS.lock().unwrap()[self.index()];
        let cpu = thread::available_parallelism().map_or(2, usize::from);
        (if last == 0 { self.initial() } else { last }).min((cpu / 2).clamp(1, 4) as u8)
    }
}

#[derive(Default)]
struct DecodeCost {
    values: [u32; 32],
    count: usize,
    key: usize,
}

impl DecodeCost {
    fn recommendation(current: u8, p95: Duration, period: Duration) -> u8 {
        if p95 > period / 2 {
            (current * 2).min(4)
        } else if p95 < period / 7 {
            (current / 2).max(1)
        } else {
            current
        }
    }

    fn record(&mut self, profile: DecodeProfile, elapsed: Duration, period: Duration, threads: u8) {
        if threads == 0 {
            return;
        } // legacy runtime without telemetry
        if self.key != profile.index() {
            self.key = profile.index();
            self.count = 0;
        }
        self.values[self.count] = elapsed.as_micros().min(u32::MAX as u128) as u32;
        self.count += 1;
        if self.count == self.values.len() {
            self.count = 0;
            self.values.sort_unstable();
            let p95 = Duration::from_micros(u64::from(self.values[30]));
            NEXT_THREADS.lock().unwrap()[self.key] = Self::recommendation(threads, p95, period);
        }
    }
}

fn receive(
    mut pipe: impl Read,
    rate: Rate,
    lines: u32,
    feed: &Feed,
    audio: &SyncSender<Packet>,
    runtime: &Path,
) -> io::Result<()> {
    let mut decoder = None;
    let mut cost = DecodeCost::default();
    let mut clock = StreamClock::default();
    let mut dropped_audio = true;
    let mut payload = Vec::new();
    let mut power = crate::power::PlaybackPower::default();
    let mut header = [0u8; 5];
    let bad = io::ErrorKind::InvalidData;
    while pipe.read(&mut header[..1])? != 0 {
        pipe.read_exact(&mut header[1..])?;
        let len = u32::from_le_bytes(header[1..].try_into().unwrap()) as usize;
        let timed = matches!(header[0], b'v' | b'h');
        let prefix = if timed { TIMING_BYTES } else { 0 };
        if !(prefix + 1..=8 * 1024 * 1024 + prefix).contains(&len) {
            return Err(bad.into());
        }
        payload.resize(len, 0);
        pipe.read_exact(&mut payload)?;
        let arrival = Instant::now();
        match header[0] {
            b'L' => {
                if len != 4 {
                    return Err(bad.into());
                }
                let measured = u16::from_le_bytes([payload[0], payload[1]]);
                let reported = u16::from_le_bytes([payload[2], payload[3]]);
                if measured > 10000 || reported > measured {
                    return Err(bad.into());
                }
                if let Some(trace) = &feed.trace {
                    trace.record("remote_loss_bp", audio::qpc_now(), u64::from(measured), None, u64::from(reported));
                }
            }
            b'V' | b'H' | b'v' | b'h' => {
                let hevc = matches!(header[0], b'H' | b'h');
                let (timing, bytes) = VideoTiming::parse(&payload, timed, audio::qpc_now())?;
                let mut profile = DecodeProfile { hevc, lines, fast: rate.fps() > 45. };
                if decoder.is_none() {
                    let active = LiveDecoder::open(runtime, hevc, profile.threads()).map_err(|_| bad)?;
                    if let Some(trace) = &feed.trace {
                        trace.record(
                            "remote_slice_threads",
                            audio::qpc_now(),
                            u64::from(lines),
                            Some(u64::from(hevc)),
                            active.threads.into(),
                        );
                    }
                    decoder = Some(active);
                }
                let active = decoder.as_mut().unwrap();
                let began = Instant::now();
                let frame = active.decode(bytes, rate).map_err(|_| bad)?;
                if let Some((format, _)) = &frame {
                    profile.lines = format.height;
                    cost.record(profile, began.elapsed(), rate.period(), active.threads);
                }
                if frame.is_none() && !contains_picture(bytes, hevc) {
                    continue;
                }
                let (sequence, boundary) = clock.picture(rate, timing);
                if let Some(trace) = &feed.trace {
                    trace.record(
                        "remote_estimated_pts_us",
                        timing.received,
                        sequence,
                        None,
                        rate.time(sequence).as_micros() as u64,
                    );
                    if timing.lost > 0 {
                        trace.record("remote_lost", timing.received, sequence, None, u64::from(timing.lost));
                    }
                    if timing.recovered {
                        trace.record("remote_recovered", timing.received, sequence, None, 1);
                    }
                }
                if boundary {
                    feed.discontinuity();
                }
                if let Some((format, pixels)) = frame {
                    power.set_playing(true);
                    feed.push(CaptureFrame {
                        format,
                        sequence,
                        pts: rate.time(sequence),
                        arrival,
                        copy_time: arrival.elapsed(),
                        pixels: Arc::new(pixels),
                        file_release: None,
                    });
                }
            }
            b'A' if len.is_multiple_of(4) && len <= 23040 => {
                let sample = |bytes| f32::from(i16::from_le_bytes(bytes)) / 32768.0;
                let (stereo, _) = payload.as_chunks::<4>();
                let frames = stereo.iter().map(|&[l0, l1, r0, r1]| [sample([l0, l1]), sample([r0, r1])]).collect();
                let packet = Packet { frames, rate: 48000, time: audio::host_time(), discontinuity: dropped_audio };
                dropped_audio = audio.try_send(packet).is_err();
            }
            b'B' => {
                clock.blocked = true;
                dropped_audio = true;
                feed.signal(Signal::Lost, String::new());
            }
            _ => return Err(bad.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_console_and_one_time_pairing_fields() {
        for s in ["192.168.1.2", "10.0.0.1", "172.16.0.42", "172.31.96.2"] {
            assert!(lan(s));
        }
        for s in ["127.0.0.1", "example.org", "https://10.1.1.1", "172.32.0.1", "8.8.8.8", "10.0.0.2:80", "::1"] {
            assert!(!lan(s));
        }
        assert_eq!(pairing_id("AQIDBAUGBwg="), Some(0x0807060504030201));
        assert_eq!(pairing_id("123456789"), Some(123456789));
        for bad in ["", "a", "0", "AAAAAAAAAAA=", "AQIDBAUGBwj=", "AQIDBAUGBw==", "my-password"] {
            assert_eq!(pairing_id(bad), None);
        }
        let cfg = Config { host: "192.168.1.3".into(), keys: Some([42; 32]), ..Config::default() };
        let plain = cfg.encode();
        let mut sealed = protect(&mut plain.clone(), true).unwrap();
        assert!(!sealed.windows(32).any(|s| s == [42; 32]));
        assert!(Config::decode(&protect(&mut sealed, false).unwrap()) == Some(cfg));
        for i in 0..40 {
            assert!(Config::decode(&plain[..i]).is_none());
        }
        sealed[0] ^= 1;
        assert!(protect(&mut sealed, false).is_err());
    }

    #[test]
    fn imports_only_matching_qsettings_host_and_both_keys() {
        let ini = r#"[settings]
psn_auth_token=ignored
[registered_hosts]
1\target=1000100
1\server_nickname=Living Room
1\rp_regist_key=@ByteArray(0123456789abcdef)
1\rp_key="@ByteArray(\x1\x2\x3\x4\x5\x6\x7\x8\t\n\v\f\r\0\\\")"
2\target=1000
2\rp_regist_key=@ByteArray(0123456789abcdef)
3\target=1000
3\rp_key=@ByteArray(0123456789abcdef)
[other]
2\rp_key=@ByteArray(0123456789abcdef)"#;
        let hosts = parse_hosts(ini, 0);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].0, "#1  Living Room");
        assert_eq!(&hosts[0].1[..16], b"0123456789abcdef");
        assert_eq!(&hosts[0].1[16..], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 0, 92, 34]);
        assert!(parse_hosts(ini, 1).is_empty());
        assert!(qt_key("@ByteArray(short)").is_none());
    }

    #[test]
    fn stream_clock_preserves_loss_recovery_and_restarts() {
        for rate in [Rate::FPS_60, Rate { num: 30, den: 1 }] {
            let mut clock = StreamClock::default();
            let mut picture = |ms, lost, recovered| {
                clock.picture(rate, VideoTiming { lost, recovered, received: audio::qpc_frequency() * ms / 1000 })
            };
            assert_eq!(picture(1000u64, 0, false), (0, false));
            assert_eq!(picture(1008, 0, true), (1, false));
            assert_eq!(picture(1090, 2, true), (4, false));
            assert_eq!(picture(1095, 0, false), (5, false));
            assert_eq!(picture(2095, 4, false), (5 + u64::from(rate.num), true));
            clock.blocked = true;
            assert!(clock.picture(rate, VideoTiming::default()).1);
        }
        assert!(!contains_picture(&[0, 0, 1, 0x67, 0, 0, 1, 0x68], false));
        assert!(!contains_picture(&[0, 0, 0, 1, 0x40, 1], true));
        assert!(contains_picture(&[0, 0, 1, 0x41, 1], false));
        assert!(contains_picture(&[0, 0, 1, 0x26, 1], true));
    }

    #[test]
    fn video_timing_protocol_checks_version_and_length() {
        let mut data = vec![1, 1, 0, 0];
        data.extend(2u32.to_le_bytes());
        data.extend(100u64.to_le_bytes());
        assert!(VideoTiming::parse(&data, true, 200).is_err());
        data.extend([0, 0, 1, 0x65]);
        let (info, bytes) = VideoTiming::parse(&data, true, 200).unwrap();
        assert_eq!((info.lost, info.recovered, info.received), (2, true, 100));
        assert_eq!(bytes, [0, 0, 1, 0x65]);
        data[0] = 2;
        assert!(VideoTiming::parse(&data, true, 200).is_err());
    }

    #[test]
    fn bounded_live_framing_and_stereo_pcm() {
        let feed = Feed::new(None);
        let (tx, rx) = audio::pcm_channel();
        let read = |bytes: &[u8]| receive(bytes, Rate::FPS_60, 360, &feed, &tx, Path::new("."));
        assert!(read(&[b'V', 255, 255, 255, 255]).is_err());
        read(&[b'L', 4, 0, 0, 0, 0xe8, 3, 0xf4, 1]).unwrap();
        assert!(read(&[b'L', 4, 0, 0, 0, 0, 0, 1, 0]).is_err());
        assert!(read(&[b'L', 2, 0, 0, 0, 0, 0]).is_err());
        assert!(read(&[b'A', 4, 0, 0, 0, 1]).is_err());
        assert!(read(&[b'A', 1, 0, 0, 0, 1]).is_err());
        read(&[b'A', 4, 0, 0, 0, 0, 128, 0, 64]).unwrap();
        let pcm = rx.try_recv().unwrap();
        assert_eq!(pcm.rate, 48000);
        assert_eq!(pcm.frames, [[-1.0, 0.5]]);
    }

    #[test]
    fn slice_workers_follow_workload_and_measured_tail() {
        let small = DecodeProfile { hevc: false, lines: 360, fast: true };
        let large = DecodeProfile { hevc: true, lines: 1080, fast: true };
        assert!(small.initial() < large.initial());
        let tick = Duration::from_millis(16);
        assert_eq!(DecodeCost::recommendation(2, tick, tick), 4);
        assert_eq!(DecodeCost::recommendation(4, tick / 10, tick), 2);
        assert_eq!(DecodeCost::recommendation(2, tick / 3, tick), 2);
        assert_ne!(large.index(), DecodeProfile { fast: false, ..large }.index());
    }

    #[test]
    #[ignore = "Requires FFmpeg and one.h264 and one.h265 in target/lan-fixtures"]
    fn annex_b_headers_and_pictures_enter_live_feed() {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        let runtime = crate::storage::runtime("ffmpeg");
        for (name, kind) in [("one.h264", b'V'), ("one.h265", b'H')] {
            let data = fs::read(target.join("lan-fixtures").join(name)).unwrap();
            let slice = data
                .windows(4)
                .position(|s| s[..3] == [0, 0, 1] && if kind == b'V' { s[3] & 31 == 5 } else { (s[3] >> 1) & 63 <= 31 })
                .unwrap();
            let mut packets = Vec::new();
            for bytes in [&data[..slice], &data[slice..]] {
                packets.push(kind);
                packets.extend((bytes.len() as u32).to_le_bytes());
                packets.extend(bytes);
            }
            let feed = Feed::new(None);
            let (tx, _rx) = audio::pcm_channel();
            receive(&packets[..], Rate::FPS_60, 360, &feed, &tx, &runtime).unwrap();
            let (sample, _) = feed.take(Some(|_: &CaptureFrame, _| ((), true)));
            let picture = sample.frame.unwrap_or_else(|| panic!("{name} missing decoded frame"));
            assert_eq!((picture.format.width, picture.format.height), (640, 360));
            assert_eq!(picture.pixels.bytes.len(), 640 * 360 * 3 / 2);
            assert!(picture.pixels.bytes.iter().any(|&v| v > 180));
            assert_eq!((picture.sequence, picture.pts), (0, Duration::ZERO));

            // Replay a parameter header, one picture, two lost pictures and
            // a recovered picture. Verify both H.264 and HEVC decoders.
            let mut packets = Vec::new();
            let stamp = audio::qpc_now().saturating_sub(audio::qpc_frequency());
            for (bytes, lost, recovered) in [(&data[..slice], 0u32, 0), (&data[slice..], 0, 0), (&data[slice..], 2, 1)]
            {
                packets.push(kind.to_ascii_lowercase());
                packets.extend(((bytes.len() + TIMING_BYTES) as u32).to_le_bytes());
                packets.extend([1, recovered, 0, 0]);
                packets.extend(lost.to_le_bytes());
                packets.extend(stamp.to_le_bytes());
                packets.extend(bytes);
            }
            let feed = Feed::new(None);
            receive(&packets[..], Rate::FPS_60, 360, &feed, &tx, &runtime).unwrap();
            let (sample, _) = feed.take(Some(|_: &CaptureFrame, _| ((), true)));
            let picture = sample.frame.unwrap();
            assert_eq!((sample.captured, picture.sequence, picture.pts), (2, 3, Duration::from_millis(50)));
        }
    }
}
