//! Recording codecs and hardware capability checks.
mod cache;
use crate::video::Rate;
pub(crate) use cache::Inventory;
use std::{
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    thread,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoder {
    Cpu,
    Nvenc,
    Qsv,
    Vcn,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    Avc,
    Hevc,
    Vp9,
    Av1,
}
impl Codec {
    pub const ALL: [Self; 4] = [Self::Avc, Self::Hevc, Self::Vp9, Self::Av1];
    // Keep AV1 as a legacy profile ID so old preferences can be migrated.
    pub const LIVE: [Self; 3] = [Self::Avc, Self::Hevc, Self::Vp9];
    pub const LABELS: [&'static str; 4] = ["H.264", "HEVC", "VP9", "AV1"];
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Container {
    Mp4,
    Mov,
    Mkv,
    Webm,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Audio {
    Aac,
    Opus,
}

impl Container {
    pub const ALL: [Self; 4] = [Self::Mp4, Self::Mov, Self::Mkv, Self::Webm];
    pub fn extension(self) -> &'static str {
        ["mp4", "mov", "mkv", "webm"][self as usize]
    }
    pub fn supports(self, codec: Codec) -> bool {
        match self {
            Self::Mov => matches!(codec, Codec::Avc | Codec::Hevc),
            Self::Webm => matches!(codec, Codec::Vp9 | Codec::Av1),
            _ => true,
        }
    }
    pub fn recording_codecs(self) -> impl Iterator<Item = Codec> {
        Codec::LIVE.into_iter().filter(move |&codec| self.supports(codec))
    }
    pub fn supports_audio(self, audio: Audio) -> bool {
        !matches!((self, audio), (Self::Mov, Audio::Opus) | (Self::Webm, Audio::Aac))
    }
}

impl Encoder {
    pub const ALL: [Self; 4] = [Self::Cpu, Self::Nvenc, Self::Qsv, Self::Vcn];
    pub const LABELS: [&'static str; 4] = ["CPU", "NVENC", "Intel QSV", "AMD VCN"];
    pub fn name(self, codec: Codec) -> Option<&'static str> {
        Some(match (self, codec) {
            (_, Codec::Av1) => return None,
            (Self::Cpu, Codec::Vp9) => "libvpx-vp9",
            (Self::Qsv, Codec::Vp9) => "vp9_qsv",
            (_, Codec::Vp9) => return None,
            (Self::Cpu, _) => ["libopenh264", "libkvazaar"][codec as usize],
            (Self::Nvenc, _) => ["h264_nvenc", "hevc_nvenc"][codec as usize],
            (Self::Qsv, _) => ["h264_qsv", "hevc_qsv"][codec as usize],
            (Self::Vcn, _) => ["h264_amf", "hevc_amf"][codec as usize],
        })
    }

    fn configure_for(self, cmd: &mut Command, codec: Codec, mbps: f64) -> Result<(), String> {
        let target = (mbps * 1_000_000.).round() as u64;
        cmd.args([
            "-c:v",
            self.name(codec).ok_or("Unsupported video codec")?,
            "-b:v",
            &target.to_string(),
            "-pix_fmt",
            match self {
                Self::Qsv => "nv12",
                Self::Cpu => "yuv420p",
                Self::Nvenc | Self::Vcn => "d3d11",
            },
        ]);
        if self != Self::Cpu {
            // QSV selects VBR when MaxKbps is strictly greater than TargetKbps.
            cmd.args(["-maxrate:v", &(target * 3 / 2).to_string(), "-bufsize:v", &target.to_string()]);
        }
        match self {
            Self::Nvenc => {
                cmd.args(["-preset", "p4", "-tune", "ll", "-rc", "vbr", "-forced-idr", "1", "-rc-lookahead", "0"])
            }
            Self::Cpu if codec == Codec::Vp9 => {
                cmd.args(["-deadline", "realtime", "-cpu-used", "6", "-row-mt", "1", "-lag-in-frames", "0"])
            }
            Self::Qsv if codec == Codec::Vp9 => cmd.args(["-preset", "medium"]),
            Self::Qsv => cmd.args(["-preset", "medium", "-look_ahead", "0"]),
            Self::Vcn => cmd.args(["-quality", "quality", "-rc", "vbr_peak"]),
            Self::Cpu if codec == Codec::Avc => cmd.args(["-rc_mode", "bitrate", "-allow_skip_frames", "0"]),
            Self::Cpu => cmd, // The recording clock sets the HEVC GOP period.
        };
        Ok(())
    }

    // Recording probes must exercise the same low-latency options, pixel
    // format, closed GOP and NUT transport as the live process.
    pub(crate) fn configure_live(self, cmd: &mut Command, codec: Codec, mbps: f64, rate: Rate) -> Result<(), String> {
        if !Codec::LIVE.contains(&codec) {
            return Err("Unsupported recording codec".into());
        }
        self.configure_for(cmd, codec, mbps)?;
        // The recording shader already produced limited-range BT.709.
        // Tag it before upload, where software format negotiation is possible.
        if self.uses_upload() {
            cmd.args([
                "-vf",
                "setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv,format=nv12,hwupload",
            ]);
        }
        let gop = rate.fps().round().max(1.) as u32;
        if self == Encoder::Cpu && codec == Codec::Hevc {
            cmd.args(["-kvazaar-params", &format!("preset=ultrafast,open-gop=0,gop=0,period={gop}")]);
        }
        cmd.args([
            "-flags:v",
            "+global_header+cgop",
            "-bf",
            "0",
            "-g",
            &gop.to_string(),
            "-force_key_frames",
            &format!("expr:gte(n,n_forced*{gop})"),
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-fps_mode",
            "passthrough",
            "-f",
            "nut",
            "-write_index",
            "0",
            "-flush_packets",
            "1",
            "pipe:1",
        ]);
        Ok(())
    }

    fn uses_upload(self) -> bool {
        matches!(self, Self::Nvenc | Self::Vcn)
    }

    pub fn for_vendor(id: u32) -> Option<Self> {
        match id {
            0x10de => Some(Self::Nvenc),
            0x8086 => Some(Self::Qsv),
            0x1002 => Some(Self::Vcn),
            _ => None,
        }
    }

    pub const PREFERRED: [Self; 4] = [Self::Nvenc, Self::Qsv, Self::Vcn, Self::Cpu];
    pub fn preferred(mask: u32) -> Option<Self> {
        Self::PREFERRED.into_iter().find(|e| mask & e.bit() != 0)
    }
    pub fn bit(self) -> u32 {
        1 << self as u32
    }
}

// D3D11VA indices are session-local. Never save them in a profile. Both
// the trial and the real encoder receive the same adapter, which matters
// when e.g. an older Intel iGPU and a newer Arc device coexist.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EncoderDevice {
    pub engine: Encoder,
    index: u32,
}

impl EncoderDevice {
    pub const CPU: Self = Self { engine: Encoder::Cpu, index: 0 };
    pub fn command(self) -> Command {
        let mut cmd = command();
        match self.engine {
            Encoder::Cpu => {}
            Encoder::Qsv => {
                cmd.args([
                    "-init_hw_device",
                    &format!("qsv=enc:hw,child_device={},child_device_type=d3d11va", self.index),
                ]);
            }
            Encoder::Nvenc | Encoder::Vcn => {
                cmd.args(["-init_hw_device", &format!("d3d11va=enc:{}", self.index), "-filter_hw_device", "enc"]);
            }
        }
        cmd
    }
}

// The rendering GPU and the encoder need not be the same adapter. Presence
// only permits a trial. Neither a decoder profile nor an FFmpeg name proves
// that a device can encode this particular output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EncoderProbe {
    pub codec: Codec,
    pub size: [u32; 2],
    pub rate: Rate,
    pub mbps: f64,
    pub devices: u32,
}

impl EncoderProbe {
    pub fn devices(adapters: &[crate::gpu::Adapter]) -> u32 {
        adapters.iter().filter_map(|a| Encoder::for_vendor(a.vendor)).fold(Encoder::Cpu.bit(), |mask, e| mask | e.bit())
    }

    pub fn candidate(self, encoder: Encoder) -> bool {
        self.devices & encoder.bit() != 0 && encoder.name(self.codec).is_some()
    }

    fn valid(self) -> bool {
        self.rate.num != 0
            && self.rate.den != 0
            && (0.1..=1000.).contains(&self.mbps)
            && self.size.into_iter().all(|n| (2..=8192).contains(&n) && n % 2 == 0)
    }

    // None means the test could not run. Never persist a timeout or a missing executable.
    fn test(self, device: EncoderDevice) -> Option<bool> {
        let encoder = device.engine;
        let Self { codec, size: [w, h], rate, mbps, .. } = self;
        if !self.candidate(encoder) || !self.valid() {
            return Some(false);
        }
        let mut cmd = device.command();
        let input = format!("color=size={w}x{h}:rate={}/{},format=nv12", rate.num, rate.den);
        cmd.args(["-f", "lavfi", "-i", &input, "-frames:v", "1"]);
        encoder.configure_live(&mut cmd, codec, mbps, rate).ok()?;
        run_probe(cmd)
    }

    pub fn select(self, engine: Encoder, adapters: &[crate::gpu::Adapter]) -> Option<EncoderDevice> {
        if !self.valid() || !self.candidate(engine) {
            return None;
        }
        Inventory::get(adapters).select(self, engine, adapters)
    }
}

fn run_probe(mut cmd: Command) -> Option<bool> {
    use std::time::{Duration, Instant};
    let mut child = cmd.stderr(Stdio::null()).spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s.success()),
            Ok(None) if start.elapsed() < Duration::from_secs(12) => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

pub(crate) fn command() -> Command {
    let mut cmd = base_command();
    cmd.arg("-xerror");
    cmd
}

pub(crate) fn base_command() -> Command {
    let mut cmd = Command::new(crate::storage::runtime("recording").join("ffmpeg.exe"));
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-nostats"]);
    cmd
}
