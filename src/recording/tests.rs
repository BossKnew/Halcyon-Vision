use super::*;
use crate::video::{PixelFormat, Transfer};
#[test]
fn recording_volume_detection() {
    let root = storage::root();
    let name = filesystem(&root).unwrap();
    assert!(!name.is_empty());
    assert_eq!(fat32(&root.join("nonexistent-record-dir")), name.eq_ignore_ascii_case("FAT32"));
    eprintln!("Recording volume: {name}");
}

#[test]
fn incompatible_preferences_are_corrected_on_load_and_format_change() {
    let mut c = Config {
        container: Container::Mp4,
        codec: Codec::Vp9,
        encoder: Some(Encoder::Vcn),
        audio: Audio::Opus,
        hz: 44100,
        ..Default::default()
    };
    c.normalize();
    assert_eq!((c.codec, c.audio, c.hz, c.encoder), (Codec::Vp9, Audio::Opus, 48000, None));
    c.container = Container::Mov;
    c.normalize();
    assert_eq!((c.codec, c.audio), (Codec::Avc, Audio::Aac));
    c.container = Container::Webm;
    c.encoder = Some(Encoder::Nvenc);
    c.hz = 44100;
    c.normalize();
    assert_eq!((c.codec, c.audio, c.hz, c.encoder), (Codec::Vp9, Audio::Opus, 48000, None));
}

#[test]
fn legacy_av1_recording_preferences_migrate_to_supported_codecs() {
    for container in Container::ALL {
        let mut c = Config { container, codec: Codec::Av1, encoder: Some(Encoder::Cpu), ..Default::default() };
        assert_eq!(container.supports(Codec::Av1), container != Container::Mov);
        assert!(!container.recording_codecs().any(|codec| codec == Codec::Av1));
        let request = c.probe([3840, 2160], Rate::FPS_120, u32::MAX);
        for engine in Encoder::ALL {
            assert!(!request.candidate(engine));
            assert!(engine.configure_live(&mut codec::command(), Codec::Av1, 25., Rate::FPS_60).is_err());
        }
        c.normalize();
        assert_eq!(c.encoder, None);
        assert_eq!(c.codec, if container == Container::Webm { Codec::Vp9 } else { Codec::Avc });
    }
}

#[test]
fn fractional_target_and_fixed_size() {
    let f = VideoFormat {
        width: 1920,
        height: 1080,
        rate: Rate::FPS_5994,
        transfer: Transfer::Sdr,
        pixel: PixelFormat::Nv12,
        full_range: false,
    };
    let mut s = Settings { dedup: DedupMode::HalfRate, generation_enabled: true, multiplier: 2, ..Default::default() };
    s.video.upscaler = Upscaler::Off;
    let mut c = Config::default();
    assert_eq!(c.output(f, s, [3840, 2160], 59.94), ([1920, 1080], Rate::FPS_5994));
    s.video.upscaler = Upscaler::Vsr;
    assert_eq!(c.output(f, s, [3840, 2160], 59.94).0, [3840, 2160]);
    c.short = Some(1080);
    let game_4k = VideoFormat { width: 3840, height: 2160, ..f };
    assert_eq!(c.output(game_4k, s, [3840, 2160], 59.94).0, [1920, 1080]);
    c.fps = Some(Rate::FPS_60);
    c.short = Some(1440);
    assert_eq!(c.output(f, s, [3840, 2160], 59.94), ([2560, 1440], Rate::FPS_60));
}
#[test]
fn pcm_does_not_accumulate_fractional_error_and_mutes_on_loss() {
    let (tx, rx) = mpsc::sync_channel(2);
    tx.send(Packet { time: 2., rate: 48000, frames: vec![[1., -1.]; 48048], discontinuity: false }).unwrap();
    let mut pcm = Timeline { rx, pending: None };
    let mut total = 0;
    for i in 0..60 {
        let chunk = pcm.render(2., Rate::FPS_5994, i, i == 1);
        total += chunk.len();
        assert!(chunk.iter().all(|p| *p == if i == 1 { [0., 0.] } else { [1., -1.] }));
    }
    assert_eq!(total, 48048);
}

// Exercise the real encoder with independent PCM and raw video inputs at
// 120 Hz. A lost video feed must neither stall the mux nor leak audio.
#[test]
#[ignore = "needs packaged encoder and decoder"]
fn loss_and_resume() {
    let dir = stem(&storage::root().join("data/record-tests"));
    fs::create_dir_all(&dir).unwrap();
    let session = Session {
        config: Config { dir: dir.clone(), mbps: 2., ..Default::default() },
        size: [320, 184],
        rate: Rate::FPS_120,
        enc: codec::EncoderDevice::CPU,
        path: stem(&dir),
        ceiling: 0,
    };
    let status = Arc::new(Progress::default());
    let (tx, rx) = mpsc::sync_channel(1);
    let freq = audio::qpc_frequency();
    let start = audio::qpc_now();
    let frames = (0..96000).map(|i| [0.25 * (i as f32 * 0.1).sin(); 2]).collect();
    tx.send(Packet { time: start as f64 / freq as f64, rate: 48000, frames, discontinuity: false }).unwrap();
    let mut pictures = 0;
    session
        .run(status.clone(), Some(rx), |buf| {
            let now = audio::qpc_now();
            let ms = (now - start) * 1000 / freq;
            status.lost.store((500..1250).contains(&ms), Relaxed);
            if ms >= 1750 {
                status.stop()
            }
            if pictures == 0 || (pictures == 1 && ms >= 1250) {
                buf.fill(128);
                buf[..320 * 184].fill(if pictures == 0 { 32 } else { 212 });
                pictures += 1;
                return now as i64;
            }
            0
        })
        .unwrap();
    let decode = |args: &[&str]| {
        let out = codec::command()
            .stdout(Stdio::piped())
            .arg("-i")
            .arg(session.path.with_extension("mp4"))
            .args(args)
            .arg("-")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    };
    let video = decode(&["-map", "0:v:0", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "gray"]);
    let count = video.len() / (320 * 184);
    assert_eq!(count as u64, status.written.load(Relaxed));
    assert!(count >= 190);
    assert!(video.chunks_exact(320 * 184).take(130).all(|pic| pic[0] < 64));
    assert!(video.chunks_exact(320 * 184).skip(175).all(|pic| pic[0] > 170));
    let pcm = decode(&["-map", "0:a:0", "-ac", "1", "-f", "f32le"]);
    let peak = |ms: usize| {
        pcm[ms * 48 * 4..(ms + 100) * 48 * 4]
            .chunks_exact(4)
            .map(|p| f32::from_le_bytes(p.try_into().unwrap()).abs())
            .fold(0., f32::max)
    };
    assert!(peak(220) > 0.1 && peak(810) < 0.001 && peak(1450) > 0.1);
    assert!(pcm.len().abs_diff(count * 400 * 4) < 4096 * 4);
    eprintln!("{count} CFR frames, audio and video held and resumed");
}

// Runs beside the packaged runtimes. Each decoded picture carries its index
// in eight luma blocks so duplicate and missing pictures are both detectable.
#[test]
#[ignore = "needs packaged encoder and decoder"]
fn split_roundtrip() {
    let dir = stem(&storage::root().join("data/record-tests"));
    fs::create_dir_all(&dir).unwrap();
    eprintln!("{}", dir.display());
    for (container, codec, audio, sound) in [
        (Container::Mp4, Codec::Avc, Audio::Aac, true),
        (Container::Mp4, Codec::Vp9, Audio::Aac, true),
        (Container::Mp4, Codec::Vp9, Audio::Opus, true),
        (Container::Mov, Codec::Hevc, Audio::Aac, false),
        (Container::Mkv, Codec::Avc, Audio::Opus, true),
        (Container::Webm, Codec::Vp9, Audio::Opus, true),
    ] {
        let config = Config { dir: dir.clone(), container, codec, audio, mbps: 2., ..Default::default() };
        let session = Session {
            config,
            size: [320, 184],
            rate: Rate::FPS_5994,
            enc: codec::EncoderDevice::CPU,
            path: stem(&dir),
            ceiling: 580000,
        };
        let status = Arc::new(Progress::default());
        let frames = 211;
        eprintln!("{container:?} {codec:?} {audio:?}");
        let pcm = sound.then(|| (0..frames).map(|i| vec![[0.1, -0.1]; if i % 5 == 0 { 800 } else { 801 }]));
        session
            .stream(status.clone(), pcm, |video| {
                let mut pixels = vec![128u8; 320 * 184 * 3 / 2];
                let mut seed = 42u32;
                for i in 0..frames {
                    for p in &mut pixels[320 * 48..320 * 184] {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        *p = (seed >> 25) as u8 + 64;
                    }
                    for row in pixels[..320 * 48].chunks_exact_mut(320) {
                        for (bit, block) in row.chunks_exact_mut(40).enumerate() {
                            block.fill(if i & (1 << bit) == 0 { 32 } else { 212 });
                        }
                    }
                    video.write_all(&pixels).map_err(|e| e.to_string())?;
                }
                Ok(frames)
            })
            .unwrap();
        let parts = status.part.load(Relaxed);
        assert!(parts >= 2);
        let mut count = 0;
        for part in 1..=parts {
            let file = session.path.with_file_name(format!(
                "{}_Part{part:03}.{}",
                session.path.file_name().unwrap().to_string_lossy(),
                container.extension()
            ));
            assert!(file.metadata().unwrap().len() < session.ceiling);
            let out = codec::command()
                .stdout(Stdio::piped())
                .arg("-i")
                .arg(&file)
                .args(["-map", "0:v:0", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert!(!out.stdout.is_empty());
            for pic in out.stdout.chunks_exact(320 * 184) {
                let id = (0..8).map(|b| ((pic[320 * 20 + 40 * b + 20] > 128) as u64) << b).sum::<u64>();
                assert_eq!(id, count, "{file:?}");
                count += 1;
            }
            if sound {
                let audio = codec::command()
                    .stdout(Stdio::piped())
                    .arg("-i")
                    .arg(&file)
                    .args(["-map", "0:a:0", "-f", "f32le", "-"])
                    .output()
                    .unwrap();
                assert!(
                    audio.status.success() && !audio.stdout.is_empty(),
                    "{}",
                    String::from_utf8_lossy(&audio.stderr)
                );
            }
        }
        assert_eq!(count, frames);
        eprintln!("{parts} parts, {count} adjacent frames");
    }
}
