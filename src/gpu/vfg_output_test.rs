use super::{Gpu, Texture, Vfg, hal_gpu_read_row, status};
use crate::{
    simulation,
    video::{BufferPool, CaptureFrame, PixelFormat, Rate, Transfer, VideoFormat},
};
use std::{
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::HWND;

pub(crate) fn runtime_dir() -> PathBuf {
    let dir = crate::storage::runtime("nvidia-vfg");
    assert!(dir.join("nvVFXVideoFrameGeneration.dll").is_file(), "Stage the NVIDIA VFG runtime first");
    dir
}

fn generate(effect: &Vfg, textures: &[Rc<Texture>], first: usize, index: u32, factor: u32) -> Texture {
    generate_at(effect, textures, first, index as f32 / factor as f32, factor)
}

pub(super) fn generate_at(effect: &Vfg, textures: &[Rc<Texture>], first: usize, at: f32, factor: u32) -> Texture {
    let next = (first + 1) % textures.len();
    generate_pair(effect, (&textures[first], first as u64), (&textures[next], next as u64), at, factor)
}

pub(super) fn generate_pair(
    effect: &Vfg,
    (previous, previous_id): (&Rc<Texture>, u64),
    (current, current_id): (&Rc<Texture>, u64),
    at: f32,
    factor: u32,
) -> Texture {
    let start = Instant::now();
    let wait = || {
        if let Some(event) = effect.ready_event() {
            unsafe {
                windows::Win32::System::Threading::WaitForSingleObject(event, 10);
            }
        } else {
            thread::yield_now();
        }
    };
    while !effect.submit(previous, current, previous_id, current_id, at, factor).unwrap() {
        let _ = effect.collect().unwrap();
        assert!(start.elapsed() < Duration::from_secs(5), "VFG input remained busy");
        wait();
    }
    loop {
        if let Some((image, _)) = effect.collect().unwrap() {
            return image;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "VFG timed out at {at} ({factor}x)");
        wait();
    }
}

#[test]
#[ignore = "Measures complete input pairs on a real 4K NVIDIA VFG device"]
fn vfg_full_frame_equivalence_and_pair_times() {
    for (pixel, transfer) in [(PixelFormat::Nv12, Transfer::Sdr), (PixelFormat::P010, Transfer::Pq)] {
        let gpu = Gpu::new(HWND::default()).unwrap();
        let format = VideoFormat { width: 3840, height: 2160, rate: Rate::FPS_60, pixel, transfer, full_range: false };
        gpu.set_format(format).unwrap();
        let pool = BufferPool::default();
        let textures = [1, 5, 9]
            .map(|sequence| {
                let mut buf = pool.buffer(format.byte_len());
                if format.is_hdr() {
                    buf.color.primaries = 9;
                    buf.color.matrix = 4;
                    buf.color.scene_peak = 1200;
                }
                simulation::draw(&mut buf.bytes, format, sequence);
                gpu.upload(
                    &CaptureFrame {
                        sequence,
                        format,
                        pts: format.rate.time(sequence),
                        arrival: Instant::now(),
                        copy_time: Duration::ZERO,
                        pixels: Arc::new(buf),
                        file_release: None,
                    },
                    false,
                )
                .unwrap()
                .unwrap()
            })
            .map(Rc::new);
        for quality in [0, 1, 2] {
            let mut load = gpu.load_vfg(&runtime_dir(), [format.width, format.height], quality, format.is_hdr(), true);
            let start = Instant::now();
            let effect = loop {
                if let Some(result) = load.poll() {
                    break result.unwrap();
                }
                assert!(start.elapsed() < Duration::from_secs(25));
                thread::sleep(Duration::from_millis(1));
            };
            for factor in [2, 3, 4] {
                if factor == 2 && quality != 2 {
                    continue;
                }
                // Compare the actual cached phases, including FP16 PQ output.
                effect.set_indexed(false);
                let reference: Vec<_> = (1..factor)
                    .map(|index| gpu.read_surface(&generate(&effect, &textures, 1, index, factor), format))
                    .collect();
                effect.set_indexed(true);
                let _primer = generate(&effect, &textures, 0, 1, factor);
                for index in 1..factor {
                    let indexed = gpu.read_surface(&generate(&effect, &textures, 1, index, factor), format);
                    let sample = effect.last_sample();
                    assert!(sample.indexed, "{:?}", effect.index_error());
                    assert_eq!(sample.features_reused, index > 1, "{:?}", effect.index_error());
                    assert_eq!(sample.spatial_reused, quality == 2 && index == 1);
                    let changed = reference[(index - 1) as usize].iter().zip(&indexed).filter(|(x, y)| x != y).count();
                    assert_eq!(changed, 0, "{transfer:?} quality={quality} t={index}/{factor}");
                }
                if factor == 3 {
                    // Alternate explicit quarter/eighth and SDK thirds on one effect.
                    // Queued second jobs must use the matching second phase.
                    effect.batch_outputs();
                    effect.set_indexed(false);
                    let eighths = [3.0 / 8.0, 5.0 / 8.0];
                    let expected = eighths.map(|t| gpu.read_surface(&generate_at(&effect, &textures, 1, t, 3), format));
                    let quarters = [0.5, 0.75];
                    let quarter_images =
                        quarters.map(|t| gpu.read_surface(&generate_at(&effect, &textures, 1, t, 3), format));
                    effect.set_indexed(true);
                    for (ts, images) in [
                        (eighths, &expected[..]),
                        (quarters, &quarter_images[..]),
                        ([1.0 / 3.0, 2.0 / 3.0], &reference[..]),
                        (eighths, &expected[..]),
                        (quarters, &quarter_images[..]),
                    ] {
                        effect.reset_history();
                        for (index, t) in ts.into_iter().enumerate() {
                            let actual = gpu.read_surface(&generate_at(&effect, &textures, 1, t, 3), format);
                            assert_eq!(effect.last_sample().features_reused, index == 1, "{:?}", effect.index_error());
                            assert!(
                                actual == images[index],
                                "{transfer:?} quality={quality} 3x phase {t} differs from uncached output"
                            );
                        }
                    }
                }
                if factor == 2 {
                    // Time continuous A→B, B→C, C→A rotations. Resetting the
                    // bindings before each pair would suppress spatial reuse.
                    let mut costs = [Vec::new(), Vec::new()];
                    for cycle in 0..4 {
                        for boost in [cycle % 2 == 0, cycle % 2 != 0] {
                            effect.set_indexed(boost);
                            effect.reset_history();
                            for i in 0..18 {
                                let _image = generate(&effect, &textures, i % textures.len(), 1, 2);
                                let sample = effect.last_sample();
                                assert_eq!(sample.spatial_reused, boost && i > 0);
                                if i >= 3 {
                                    assert!(sample.gpu_ms > 0.);
                                    costs[boost as usize].push(sample.gpu_ms);
                                }
                            }
                        }
                    }
                    for (boost, times) in costs.iter_mut().enumerate() {
                        times.sort_by(f32::total_cmp);
                        println!(
                            "4K {transfer:?} high 2x continuous boost={boost} n={} CUDA_ms_median={:.3} CUDA_ms_p95={:.3}",
                            times.len(),
                            (times[29] + times[30]) * 0.5,
                            times[56]
                        );
                    }
                    continue;
                }
                if format.is_hdr() {
                    continue;
                }
                let mut pair_ms = [Vec::new(), Vec::new()];
                for cycle in 0..10 {
                    // Run both modes against the same pair and alternate their order.
                    let first = cycle % textures.len();
                    for indexed in [cycle % 2 == 0, cycle % 2 != 0] {
                        effect.set_indexed(indexed);
                        effect.reset_history();
                        let mut total = 0.0;
                        for index in 1..factor {
                            let _image = generate(&effect, &textures, first, index, factor);
                            let sample = effect.last_sample();
                            assert_eq!(sample.indexed, indexed);
                            assert_eq!(sample.input_reused, index > 1);
                            assert!(sample.gpu_ms > 0.0);
                            total += sample.gpu_ms;
                        }
                        if cycle >= 2 {
                            pair_ms[indexed as usize].push(total);
                        }
                    }
                }
                for (indexed, samples) in pair_ms.iter_mut().enumerate() {
                    samples.sort_by(f32::total_cmp);
                    let median = (samples[3] + samples[4]) * 0.5;
                    println!(
                        "4K complete pair quality={quality} factor={factor} indexed={indexed} samples={} CUDA_ms_median={median:.3}",
                        samples.len()
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "Profiles the original NVIDIA High model at the exact playback and candidate inference sizes"]
fn vfg_high_inference_sizes() {
    let runtime = runtime_dir();
    for [width, height] in
        [[3840, 1646], [1920, 824], [1920, 1080], [1280, 720], [1280, 548], [960, 540], [960, 412], [640, 360]]
    {
        let gpu = Gpu::new(HWND::default()).unwrap();
        let format = VideoFormat {
            width,
            height,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            transfer: Transfer::Sdr,
            full_range: false,
        };
        gpu.set_format(format).unwrap();
        let pool = BufferPool::default();
        let textures = [1, 5]
            .map(|sequence| {
                let mut buf = pool.buffer(format.byte_len());
                simulation::draw(&mut buf.bytes, format, sequence);
                gpu.upload(
                    &CaptureFrame {
                        sequence,
                        format,
                        pts: format.rate.time(sequence),
                        arrival: Instant::now(),
                        copy_time: Duration::ZERO,
                        pixels: Arc::new(buf),
                        file_release: None,
                    },
                    false,
                )
                .unwrap()
                .unwrap()
            })
            .map(Rc::new);
        let mut load = gpu.load_vfg(&runtime, [width, height], 2, false, true);
        let start = Instant::now();
        let effect = loop {
            if let Some(result) = load.poll() {
                break result.unwrap();
            }
            assert!(start.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(1));
        };
        effect.set_indexed(false);
        let mut timings = Vec::new();
        for run in 0..8 {
            for index in 1..4 {
                let _ = generate(&effect, &textures, run % 2, index, 4);
                if run >= 2 {
                    timings.push(effect.last_sample().gpu_ms);
                }
            }
        }
        timings.sort_by(f32::total_cmp);
        println!("native_high {}x{} CUDA_ms={:.3}", width, height, timings[timings.len() / 2]);
    }
}

#[test]
#[ignore = "Requires HALCYON_VFG_TEST_MOVIE, bundled FFmpeg and an NVIDIA GPU"]
fn vfg_file_phases_match_across_moving_edges() {
    for quality in [0, 1, 2] {
        compare_file_phases(quality);
    }
}

fn compare_file_phases(quality: u32) {
    let movie = PathBuf::from(std::env::var_os("HALCYON_VFG_TEST_MOVIE").unwrap());
    let runtime = runtime_dir();
    let dump = std::env::var_os("HALCYON_VFG_COMPARE_DIR").filter(|_| quality == 2).map(PathBuf::from);
    let gpu = Gpu::new(HWND::default()).unwrap();
    let mut effect = None;
    for second in [7, 18, 30, 44, 70, 93] {
        let frames = crate::file_playback::vfg_test_frames::<5>(&movie, Duration::from_secs(second));
        let format = frames[0].format;
        assert!(frames.windows(2).all(|p| p[0].pts < p[1].pts && p[0].format == p[1].format));
        assert!(!format.is_hdr());
        let vfg = effect.get_or_insert_with(|| {
            gpu.set_format(format).unwrap();
            let mut loading = gpu.load_vfg(&runtime, [format.width, format.height], quality, false, false);
            let start = Instant::now();
            loop {
                if let Some(result) = loading.poll() {
                    break result.unwrap();
                }
                assert!(start.elapsed() < Duration::from_secs(30));
                thread::sleep(Duration::from_millis(1));
            }
        });
        let textures = frames.each_ref().map(|frame| Rc::new(gpu.upload(frame, false).unwrap().unwrap()));
        if let Some(dir) = &dump {
            for (i, image) in textures.iter().enumerate() {
                std::fs::write(dir.join(format!("{second}-input-{i}.rgba")), gpu.read_surface(image, format)).unwrap();
            }
        }
        vfg.batch_outputs();
        vfg.set_indexed(false);
        vfg.reset_history();
        let mut references = Vec::new();
        for pair in 0..4 {
            for i in 1..4 {
                references.push(gpu.read_surface(&generate(vfg, &textures, pair, i, 4), format));
            }
        }
        vfg.set_indexed(true);
        for (j, reference) in references.iter().enumerate() {
            let pair = j / 3;
            let index = j as u32 % 3 + 1;
            let output = gpu.read_surface(&generate(vfg, &textures, pair, index, 4), format);
            let sample = vfg.last_sample();
            assert_eq!(sample.features_reused, index > 1, "{:?}", vfg.index_error());
            assert_eq!(sample.spatial_reused, quality == 2 && pair > 0 && index == 1);
            assert_eq!(
                reference.iter().zip(&output).filter(|(a, b)| a != b).count(),
                0,
                "Changed components at {second}s pair {pair}, t={index}/4"
            );
            if let Some(dir) = &dump {
                std::fs::write(dir.join(format!("{second}-{pair}-{index}.rgba")), &output).unwrap();
            }
        }
        if second == 44 && quality == 2 {
            // Time resident D3D inputs through all three resolved pictures. A
            // row readback on the final picture fences the complete pair.
            let mut row = vec![0; format.width as usize * 4];
            for cycle in 0..8 {
                vfg.reset_history();
                for pair in 0..4 {
                    let start = Instant::now();
                    for index in 1..=3 {
                        let image = generate(vfg, &textures, pair, index, 4);
                        if index == 3 {
                            assert!(
                                status(unsafe { hal_gpu_read_row(gpu.handle(), image.slot, 0, row.as_mut_ptr()) })
                                    .unwrap()
                            );
                        }
                    }
                    if cycle >= 2 {
                        println!("Resident 44s pair {cycle} {pair} {} us", start.elapsed().as_micros());
                    }
                }
            }
        }
        // An expired first quarter must not shift the two remaining outputs.
        vfg.reset_history();
        for index in [2, 3] {
            let late_start = gpu.read_surface(&generate(vfg, &textures, 0, index, 4), format);
            assert!(late_start == references[index as usize - 1]);
            assert_eq!(vfg.last_sample().features_reused, index == 3);
        }
        // Reverse two resident inputs, then jump to a later phase after reset.
        let _ = generate(vfg, &textures, 1, 1, 4);
        vfg.reset_history(); // The two queued later phases can still be in flight.
        let swapped = [textures[4].clone(), textures[3].clone()];
        let reversed = gpu.read_surface(&generate(vfg, &swapped, 0, 2, 3), format);
        assert!(!vfg.last_sample().features_reused);
        vfg.reset_history();
        let fresh = gpu.read_surface(&generate(vfg, &swapped, 0, 2, 3), format);
        assert!(reversed == fresh);
        let _ = generate(vfg, &swapped, 0, 1, 2);
        assert!(!vfg.last_sample().features_reused);
        vfg.set_indexed(false);
        let mut thirds = Vec::new();
        for pair in 0..4 {
            for index in 1..3 {
                thirds.push(gpu.read_surface(&generate(vfg, &textures, pair, index, 3), format));
            }
        }
        vfg.set_indexed(true);
        for (j, reference) in thirds.iter().enumerate() {
            let pair = j / 2;
            let index = j as u32 % 2 + 1;
            let output = gpu.read_surface(&generate(vfg, &textures, pair, index, 3), format);
            assert_eq!(vfg.last_sample().spatial_reused, quality == 2 && pair > 0 && index == 1);
            assert!(reference == &output, "Changed components at {second}s pair {pair}, t={index}/3");
        }
        println!(
            "At {second}s all 8 thirds and 12 quarters match native quality={quality}, {}x{}",
            format.width, format.height
        );
    }
}

#[test]
#[ignore = "Compares every pixel at every 3x/4x phase of HALCYON_VFG_TEST_MOVIE on an NVIDIA GPU"]
fn vfg_entire_film_matches_native_high() {
    let movie = PathBuf::from(std::env::var_os("HALCYON_VFG_TEST_MOVIE").unwrap());
    let runtime = runtime_dir();
    let mut frames = crate::file_playback::vfg_test_stream(&movie, None);
    let first = frames.next().expect("Empty film");
    let format = first.format;
    let gpu = Gpu::new(HWND::default()).unwrap();
    gpu.set_format(format).unwrap();
    let mut loading = gpu.load_vfg(&runtime, [format.width, format.height], 2, format.is_hdr(), false);
    let start = Instant::now();
    let vfg = loop {
        if let Some(result) = loading.poll() {
            break result.unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(30));
        thread::sleep(Duration::from_millis(1));
    };
    vfg.batch_outputs();
    let upload = |f: &CaptureFrame| Rc::new(gpu.upload(f, false).unwrap().unwrap());
    let mut images = vec![upload(&first)];
    let mut pairs = 0;
    loop {
        // Keep one preceding pair to prime the spatial history after each
        // native reference pass. At most six of the eight texture slots are held.
        let begin = images.len() - 1;
        images.extend(frames.by_ref().take(4).map(|f| upload(&f)));
        let end = images.len() - 1;
        if begin == end {
            break;
        }
        for factor in [3, 4] {
            vfg.set_indexed(false);
            vfg.reset_history();
            let mut reference = Vec::new();
            for pair in begin..end {
                for index in 1..factor {
                    reference.push(gpu.read_surface(&generate(&vfg, &images, pair, index, factor), format));
                }
            }
            vfg.set_indexed(true);
            if begin != 0 {
                let _ = generate(&vfg, &images, begin - 1, 1, factor);
            }
            let mut reference = reference.into_iter();
            for pair in begin..end {
                for index in 1..factor {
                    let actual = gpu.read_surface(&generate(&vfg, &images, pair, index, factor), format);
                    let sample = vfg.last_sample();
                    assert!(sample.indexed && sample.features_reused == (index > 1));
                    assert_eq!(sample.spatial_reused, pair > 0 && index == 1);
                    assert!(
                        reference.next().unwrap() == actual,
                        "Pixel mismatch at source pair {}, phase {index}/{factor}",
                        pairs + pair - begin
                    );
                }
            }
        }
        pairs += end - begin;
        images.drain(..end - 1);
        if pairs % 256 == 0 {
            println!("Verified {pairs} consecutive pairs");
        }
    }
    assert!(pairs > 0);
    println!(
        "{} source frames, {} thirds and {} quarters byte-identical to full native High",
        pairs + 1,
        pairs * 2,
        pairs * 3
    );
}
