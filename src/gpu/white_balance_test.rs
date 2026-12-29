use super::*;
use crate::video::{BufferPool, PixelFormat, Rate, Transfer, VideoFormat};
use std::{fs, io::Write, sync::Arc, time::Instant};

fn frame(format: VideoFormat, bytes: Vec<u8>) -> CaptureFrame {
    let mut pixels = BufferPool::default().buffer(0);
    pixels.bytes = bytes;
    CaptureFrame {
        format,
        pixels: Arc::new(pixels),
        file_release: None,
        sequence: 1,
        pts: Duration::ZERO,
        arrival: Instant::now(),
        copy_time: Duration::ZERO,
    }
}

fn rgb_frame(width: u32, height: u32, rgb: &[u8]) -> CaptureFrame {
    assert_eq!(rgb.len(), width as usize * height as usize * 3);
    let bytes = rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    let format = VideoFormat {
        width,
        height,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Rgb32,
        full_range: true,
        transfer: Transfer::Sdr,
    };
    frame(format, bytes)
}

fn read_row(gpu: &Gpu, texture: &Texture, y: u32, row: &mut [u8]) {
    assert!(status(unsafe { hal_gpu_read_row(gpu.handle(), texture.slot, y, row.as_mut_ptr()) }).unwrap());
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn white_balance_sdr_controls_and_temporal_history() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let (w, h) = (256, 128);
    let ramp = |tint: [f32; 3], flat| {
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let v = if flat { 120 } else { 48 + (x * 7 + y * 3) % 150 };
                rgb.extend(tint.map(|scale| (v as f32 * scale).round() as u8));
            }
        }
        rgb_frame(w, h, &rgb)
    };
    let green = ramp([0.85, 1.06, 0.90], false);
    let yellow = ramp([1.03, 1.00, 0.78], false);
    let neutral = ramp([1.0; 3], false);
    let flat = ramp([0.85, 1.06, 0.90], true);
    gpu.set_format(green.format).unwrap();
    let render = |input: &CaptureFrame, mode, adaptation| {
        let tex = gpu.upload_balanced(input, false, mode, adaptation).unwrap().unwrap();
        let mut rgba = vec![0; w as usize * 4];
        read_row(&gpu, &tex, 20, &mut rgba);
        rgba
    };
    let original = render(&green, WhiteBalance::Off, 1.0);
    let flat_original = render(&flat, WhiteBalance::Off, 1.0);
    let neutral_original = render(&neutral, WhiteBalance::Off, 1.0);
    for mode in WhiteBalance::ALL.into_iter().filter(|m| *m != WhiteBalance::Off) {
        assert_eq!(render(&flat, mode, 1.0), flat_original);
        assert_eq!(render(&neutral, mode, 1.0), neutral_original);
        let corrected = render(&green, mode, 1.0);
        assert!(
            corrected
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap() <= 2)
        );
        let mixed = render(&yellow, mode, 0.05);
        let reset = render(&yellow, mode, 1.0);
        let error = |row: &[u8]| row.as_chunks::<4>().0.iter().map(|p| p[0].abs_diff(p[2]) as u32).sum::<u32>();
        assert!(error(&reset) < error(&mixed));
        assert_eq!(render(&green, WhiteBalance::Off, 1.0), original);
        assert_eq!(render(&green, mode, 0.01), corrected, "stale gains on re-enable");
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn white_balance_smart_protects_pavement_beside_green_texture() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let (w, h) = (384u32, 192u32);
    for (coverage, base, contrast) in [(35, 104, 3), (65, 104, 3), (50, 38, 1), (50, 45, 1)] {
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                // The low-contrast surface has a blue deficit. The
                // most prominent edges instead belong to green foliage.
                let (level, tint) = if y * 100 < h * coverage {
                    let seed = (x + y * w).wrapping_mul(0x9e3779b9u32);
                    (24 + (seed ^ (seed >> 17)) % 102, [0.80, 1.0, 0.73])
                } else {
                    (base + (x / 17 + y / 21) % 8 * contrast, [0.97, 1.0, 0.84])
                };
                rgb.extend(tint.map(|c| (level as f32 * c).round() as u8));
            }
        }
        let input = rgb_frame(w, h, &rgb);
        gpu.set_format(input.format).unwrap();
        let tex = gpu.upload_balanced(&input, true, WhiteBalance::Smart, 1.0).unwrap().unwrap();
        let mut row = vec![0; w as usize * 4];
        read_row(&gpu, &tex, h - 16, &mut row);
        for p in row.chunks_exact(4) {
            let tolerance = if base < 50 { 2 } else { 5 };
            assert!(p[0].abs_diff(p[1]) <= tolerance, "red cast at {coverage}% coverage: {p:?}");
            assert!(p[2].abs_diff(p[1]) <= tolerance + 2, "blue balance at {coverage}% coverage: {p:?}");
        }
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn white_balance_adaptive_lifts_yellow_casts_on_dim_and_low_contrast_grays() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let (w, h) = (384u32, 192u32);
    for (red, blue, foliage) in [(1.01, 0.97, false), (1.03, 0.82, false), (1.03, 0.81, true), (0.97, 0.73, true)] {
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let pixel = if x < 10 {
                    [255, 222, 0]
                } else if foliage && y < h / 2 {
                    let seed = (x + y * w).wrapping_mul(0x9e3779b9);
                    let v = (30 + ((seed >> 18) % 105)) as f32;
                    [0.80 * red, 1.0, 0.73 * blue].map(|a| (v * a).round() as u8)
                } else {
                    let v = (if foliage { 71 } else { 108 } + (x * 13 + y * 7) % 11) as f32;
                    [red, 1.0, blue].map(|a| (v * a).round() as u8)
                };
                rgb.extend(pixel);
            }
        }
        let input = rgb_frame(w, h, &rgb);
        gpu.set_format(input.format).unwrap();
        let render = |strength| {
            let tex = gpu.upload_adjusted(&input, true, WhiteBalance::Smart, 1.0, strength, false).unwrap().unwrap();
            let mut row = vec![0; w as usize * 4];
            read_row(&gpu, &tex, h - 12, &mut row);
            assert_eq!(row[..3], [255, 222, 0]);
            let mut sum = [0.0; 3];
            for p in row[40..].chunks_exact(4) {
                for i in 0..3 {
                    sum[i] += f32::from(p[i]) / (w - 10) as f32;
                }
            }
            sum
        };
        let [r, g, b] = render(1.0);
        assert!((r - g).abs() <= 2.0, "R/G imbalance at {red}/{blue}: {r}, {g}, {b}");
        assert!(b >= (r + g) * 0.5 - 0.5 && b <= g * 1.04, "yellow or blue cast at {red}/{blue}: {r}, {g}, {b}");
        let half = render(0.5);
        let off = render(0.0);
        assert!(off[2] < half[2] && half[2] < b, "strength at {red}/{blue}");
        assert!((off[2] / off[1] - blue).abs() < 0.006);
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn white_balance_handles_pq_and_hlg_p010() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    for transfer in [Transfer::Pq, Transfer::Hlg] {
        let (w, h) = (256usize, 64usize);
        let format = VideoFormat {
            width: w as u32,
            height: h as u32,
            rate: Rate::FPS_60,
            pixel: PixelFormat::P010,
            full_range: true,
            transfer,
        };
        gpu.set_format(format).unwrap();
        let mut words = vec![0u16; w * h * 3 / 2];
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let level = 0.30 + 0.30 * ((x * 3 + y) % 120) as f32 / 120.0;
                let (r, g, b) = (level, level * 1.025, level * 0.95);
                let luma = 0.2627 * r + 0.6780 * g + 0.0593 * b;
                let quantize = |v: f32| ((1023.0 * v).round() as u16) << 6;
                for offset in [0, 1, w, w + 1] {
                    words[y * w + x + offset] = quantize(luma);
                }
                let uv = w * h + y / 2 * w + x;
                words[uv] = quantize(512.0 / 1023.0 + (b - luma) / 1.8814);
                words[uv + 1] = quantize(512.0 / 1023.0 + (r - luma) / 1.4746);
            }
        }
        let input = frame(format, words.into_iter().flat_map(u16::to_le_bytes).collect());
        let spread = |mode| {
            let tex = gpu.upload_balanced(&input, true, mode, 1.0).unwrap().unwrap();
            gpu.read_hdr_row(&tex, w as u32, true, 1000)
                .into_iter()
                .map(|p| {
                    let rgb = [p & 1023, p >> 10 & 1023, p >> 20 & 1023];
                    rgb.iter().max().unwrap() - rgb.iter().min().unwrap()
                })
                .sum::<u32>()
        };
        let before = spread(WhiteBalance::Off);
        for mode in WhiteBalance::ALL.into_iter().filter(|m| *m != WhiteBalance::Off) {
            let after = spread(mode);
            assert!(after * 2 < before, "{transfer:?} {mode:?}: {before} -> {after}");
        }
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn white_balance_smart_tracks_translated_tints_and_rejects_flashes() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let (w, h) = (640, 320);
    // Translate the texture by whole grid cells. Without registration
    // neighboring frames cannot pass the temporal consistency check.
    let make = |tint: [f32; 3], step: i32| {
        let mut bytes = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let u = (x * 10 - 256i32).div_euclid(46) + 2 * step;
                let v = (y * 10 - 128i32).div_euclid(46) - step;
                let seed = ((u * 3571 + v * 7919) as u32).wrapping_mul(0x9e3779b9);
                let level = 62 + ((seed ^ (seed >> 17)) % 129) as u8;
                let rgb = if x < 12 { [255, 0, 0] } else { tint.map(|gain| (level as f32 * gain).round() as u8) };
                bytes.extend(rgb);
            }
        }
        rgb_frame(w as u32, h as u32, &bytes)
    };
    let neutral = make([1.0; 3], 0);
    let yellow = make([1.03, 1.0, 0.81], 1);
    let green = make([0.85, 1.06, 0.90], 2);
    gpu.set_format(neutral.format).unwrap();
    let render = |input: &CaptureFrame, adaptation, strength, locked| {
        let texture =
            gpu.upload_adjusted(input, true, WhiteBalance::Smart, adaptation, strength, locked).unwrap().unwrap();
        let mut pixels = vec![0; w as usize * 4];
        read_row(&gpu, &texture, 50, &mut pixels);
        let diag = gpu.upload_times(false).next().unwrap().tint;
        assert_eq!(pixels[..3], [255, 0, 0], "saturated HUD");
        let error = pixels[12 * 4..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u32::from(p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap()))
            .sum::<u32>();
        (diag[0] as u32, diag[3] as u32, error, diag[2])
    };
    let gray = render(&neutral, 1.0, 1.0, false);
    assert_eq!((gray.0, gray.3), (3, 0.0));
    let flash = render(&yellow, 0.20, 1.0, false);
    assert!(flash.0 == 4 && flash.1 >= 8, "unmatched yellow {flash:?}");
    assert_eq!(render(&neutral, 0.20, 1.0, false).2, 0, "transient cast affected the next frame");
    assert_eq!(render(&yellow, 0.20, 1.0, false).0, 4);
    let confirmed = render(&yellow, 0.20, 1.0, false);
    // Confirmation changes the target immediately, but the displayed
    // correction should take several originals to reach it.
    assert!(confirmed.0 == 1 && confirmed.2 > flash.2 / 2 && confirmed.2 < flash.2, "yellow {confirmed:?}");
    for _ in 0..16 {
        render(&yellow, 0.2, 1.0, false);
    }
    assert!(render(&yellow, 0.2, 1.0, false).2 * 10 < flash.2);
    let pending = render(&green, 0.2, 1.0, false);
    assert_eq!(pending.0, 4, "green {pending:?}");
    let confirmed = render(&green, 0.2, 1.0, false);
    assert!(confirmed.0 == 2 && confirmed.2 > pending.2 / 2 && confirmed.2 < pending.2, "green {confirmed:?}");
    for _ in 0..16 {
        render(&green, 0.2, 1.0, false);
    }
    let locked = render(&green, 0.2, 1.0, true);
    assert_eq!(render(&neutral, 1.0, 1.0, true).0, 2);
    let partial = render(&green, 0.2, 0.50, true);
    let original = render(&green, 0.2, 0.0, true);
    assert!(locked.2 < partial.2 && partial.2 < original.2);
    assert_eq!(render(&neutral, 1.0, 1.0, false).2, 0);

    let spatial = render(&green, 1.0, 1.0, false);
    assert!(spatial.0 == 2 && spatial.3 > 0.70, "edge routing {spatial:?}");
    // A four-cell jump exceeds the search radius. Fall back to the spatial
    // estimate. A two-cell translation should register and confirm normally.
    assert_eq!(render(&neutral, 0.2, 1.0, false).0, 3);
    let restored = make([1.0; 3], 1);
    assert_eq!(render(&green, 1.0, 1.0, false).0, 2);
    assert_eq!(render(&restored, 0.2, 1.0, false).0, 4);
    for _ in 0..28 {
        assert_eq!(render(&restored, 0.2, 1.0, false).0, 3);
    }
    assert_eq!(render(&restored, 0.2, 1.0, false).2, 0);

    // A colored surface is a poor white point, but its channel ratios
    // still carry a reliable inter-frame change after registration.
    let warm = make([1.0, 0.68, 0.39], 0);
    let warmer = make([1.03, 0.68, 0.316], 1);
    let start = render(&warm, 1.0, 1.0, false);
    assert_eq!((start.0, start.3), (0, 0.0));
    let change = render(&warmer, 0.2, 1.0, false);
    assert!(change.0 == 4 && change.1 >= 8, "warm surface {change:?}");
    assert_eq!(render(&warmer, 0.2, 1.0, false).0, 1);
}

fn photo_input(bytes: &[u8]) -> (CaptureFrame, &[u8]) {
    let mut parts = bytes.splitn(4, |&b| b == b'\n');
    assert_eq!(parts.next().unwrap(), b"P6");
    let dims: Vec<u32> = std::str::from_utf8(parts.next().unwrap())
        .unwrap()
        .split_ascii_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    assert_eq!(parts.next().unwrap(), b"255");
    let (w, h) = (dims[0], dims[1]);
    let source = parts.next().unwrap();
    let input = rgb_frame(w, h, source);
    (input, source)
}

// Exercise the actual GPU detector on paired stills. Each independent
// transition starts from a reset and has one confirmation frame. Set
// HALCYON_WB_SETTLED to also measure full frames after temporal adaptation.
#[test]
#[ignore = "Requires paired PPMs and a D3D12 adapter"]
fn white_balance_photo_transitions() {
    let folder = std::path::PathBuf::from(std::env::var_os("HALCYON_WB_PHOTOS").unwrap());
    let gpu = Gpu::new(HWND::default()).unwrap();
    let save_settled = std::env::var_os("HALCYON_WB_SETTLED").is_some();
    let mut output = fs::File::create(folder.join("transitions.csv")).unwrap();
    writeln!(output, "scene,from,to,initial,decision,confirmed,confidence,aligned_weight,green_edge_blend,settled")
        .unwrap();
    let mut count = 0;
    for entry in fs::read_dir(&folder).unwrap() {
        let path = entry.unwrap().path();
        let Some(stem) = path.file_name().unwrap().to_str().unwrap().strip_suffix("-original.ppm") else { continue };
        let states = ["original", "yellow", "green"];
        let inputs = states.map(|state| {
            let bytes = fs::read(folder.join(format!("{stem}-{state}.ppm"))).unwrap();
            photo_input(&bytes).0
        });
        gpu.set_format(inputs[0].format).unwrap();
        let step = |i: usize, adaptation, save_from: Option<&str>| {
            let frame = &inputs[i];
            assert_eq!(frame.format, inputs[0].format);
            let tex = gpu.upload_balanced(frame, true, WhiteBalance::Smart, adaptation).unwrap().unwrap();
            if let Some(from) = save_from {
                let path = folder.join(format!("{stem}-{from}-{}.settled.rgb", states[i]));
                fs::write(path, read_rgb(&gpu, &tex, frame.format)).unwrap();
            } else {
                read_row(&gpu, &tex, 0, &mut vec![0; frame.format.width as usize * 4]);
            }
            gpu.upload_times(false).next().unwrap().tint
        };
        for (a, from) in states.iter().enumerate() {
            for (b, to) in states.iter().enumerate() {
                let initial = step(a, 1.0, None);
                let decision = step(b, 0.05, None);
                let confirmed = step(b, 0.05, None);
                assert!(confirmed.iter().all(|v| v.is_finite()));
                assert!((0.0..=1.0).contains(&confirmed[2]));
                for _ in 0..47 {
                    step(b, 0.05, None);
                }
                let settled = step(b, 0.05, (save_settled && a != b).then_some(*from));
                if a == b {
                    assert_ne!(decision[0], 4.0, "false change on {stem}-{from}");
                }
                writeln!(
                    output,
                    "{stem},{from},{to},{},{},{},{:.3},{:.2},{:.3},{}",
                    initial[0], decision[0], confirmed[0], confirmed[1], decision[3], confirmed[2], settled[0]
                )
                .unwrap();
                count += 1;
            }
        }
    }
    assert_ne!(count, 0);
}

fn read_rgb(gpu: &Gpu, texture: &Texture, format: VideoFormat) -> Vec<u8> {
    let mut output = Vec::with_capacity((format.width * format.height * 3) as usize);
    let mut rgba = vec![0; format.width as usize * 4];
    for y in 0..format.height {
        read_row(gpu, texture, y, &mut rgba);
        for p in rgba.as_chunks::<4>().0 {
            output.extend_from_slice(&p[..3]);
        }
    }
    output
}

#[test]
#[ignore = "Requires RGB PPM files in HALCYON_WB_PHOTOS and a D3D12 adapter"]
fn white_balance_photo_outputs() {
    let folder = std::env::var_os("HALCYON_WB_PHOTOS").expect("Set HALCYON_WB_PHOTOS to the PPM directory");
    let gpu = Gpu::new(HWND::default()).unwrap();
    let files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "ppm"))
        .collect();
    assert!(!files.is_empty());
    for path in files {
        let bytes = fs::read(&path).unwrap();
        let (input, source) = photo_input(&bytes);
        gpu.set_format(input.format).unwrap();
        for mode in WhiteBalance::ALL {
            let tex = gpu.upload_balanced(&input, true, mode, 1.0).unwrap().unwrap();
            let output = read_rgb(&gpu, &tex, input.format);
            if mode == WhiteBalance::Off {
                assert_eq!(&output[..], source, "bypass changed pixels");
            }
            let mut file = fs::File::create(path.with_extension(format!("{}.rgb", mode.name()))).unwrap();
            file.write_all(&output).unwrap();
        }
    }
}
