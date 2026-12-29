use super::*;
use crate::settings::{FlowPreset, FlowProvider, FlowScale, NrEdition};
use crate::{
    simulation,
    video::{BufferPool, PixelFormat, Rate, VideoFormat},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn rgb_test_texture(
    gpu: &Gpu,
    width: u32,
    height: u32,
    pixel: impl Fn(usize, usize) -> [u8; 4],
) -> (VideoFormat, Texture) {
    let format = VideoFormat {
        width,
        height,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Rgb32,
        full_range: true,
        transfer: Default::default(),
    };
    gpu.format(width, height).unwrap();
    let mut pixels = BufferPool::default().buffer(format.byte_len());
    for (y, line) in pixels.bytes.chunks_exact_mut(width as usize * 4).enumerate() {
        let (row, _) = line.as_chunks_mut::<4>();
        for (x, color) in row.iter_mut().enumerate() {
            *color = pixel(x, y);
        }
    }
    let frame = CaptureFrame {
        file_release: None,
        format,
        sequence: 1,
        pts: Duration::ZERO,
        arrival: Instant::now(),
        copy_time: Duration::ZERO,
        pixels: Arc::new(pixels),
    };
    (format, gpu.upload(&frame, false).unwrap().unwrap())
}

fn changed_pixels(before: &[u8], after: &[u8]) -> usize {
    let (before, _) = before.as_chunks::<4>();
    let (after, _) = after.as_chunks::<4>();
    before.iter().zip(after).filter(|(a, b)| a != b).count()
}

#[repr(C)]
#[derive(Debug, Default)]
struct FlowProbe {
    forward: [f32; 2],
    reverse: [f32; 2],
    hardware_cost: u32,
}

unsafe extern "C" {
    fn hal_gpu_probe_overlay(device: *mut c_void, slot: u32, row: u32, output: *mut u8) -> i32;
    fn hal_gpu_probe_video(
        device: *mut c_void,
        slot: u32,
        width: u32,
        height: u32,
        hdr: u32,
        effects: *mut u32,
        row: *mut u8,
    ) -> i32;
    fn hal_flow_probe(
        device: *mut c_void,
        provider: FlowProvider,
        preset: FlowPreset,
        divisor: FlowScale,
        previous: u32,
        current: u32,
        result: *mut FlowProbe,
    ) -> i32;
    fn hal_flow_filter_probe(device: *mut c_void, provider: FlowProvider, preset: FlowPreset, values: *mut f32) -> i32;
}

#[test]
#[ignore = "Requires a GeForce RTX 20-50 series adapter and the packaged NR runtimes"]
fn dlss_nr_modifies_pixels_and_reuses_source_motion() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let format = VideoFormat {
        width: 960,
        height: 540,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    gpu.set_format(format).unwrap();
    let dir = crate::storage::runtime("dlss-nr");
    let cache = crate::storage::root().join("nr-test-cache");
    let pool = BufferPool::default();
    let upload = |seq| {
        let mut pixels = pool.buffer(format.byte_len());
        simulation::draw(&mut pixels.bytes, format, seq);
        gpu.upload(
            &CaptureFrame {
                format,
                sequence: seq,
                pts: format.rate.time(seq),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
                file_release: None,
            },
            false,
        )
        .unwrap()
        .unwrap()
    };
    let overlay_y = format.height / 2 / 28 * 28 + 14;
    let row = |texture: &Texture| {
        let mut data = vec![0; format.width as usize * 4];
        assert!(status(unsafe { hal_gpu_read_row(gpu.handle(), texture.slot, overlay_y, data.as_mut_ptr()) }).unwrap());
        data
    };
    let supported = adapter_options().0;
    let edition = NrEdition::Official.for_adapter(supported);
    let model = NrModel { edition, preset: NrPreset::B };
    for percent in [50, 100] {
        let backend = gpu.configure_nr(percent, model, NrTuning::default(), &dir, &cache).unwrap();
        assert_eq!(backend, edition as u32);
        gpu.configure_flow(FlowSettings::default(), true, true).unwrap();
        let baseline = gpu.flow_usage().1;
        let first = upload(1);
        assert_eq!(gpu.process_source(&first, 1, None, true).unwrap(), 2);
        let second = upload(5);
        let before = row(&second);
        assert_eq!(gpu.process_source(&second, 5, Some((&first, 1)), true).unwrap(), 3);
        let after = row(&second);
        assert_ne!(before, after);
        assert!(after.as_chunks::<4>().0.iter().any(|p| p[0] > 32 && p[0] < 240));
        let samples: Vec<_> = gpu.source_times().collect();
        assert_eq!(samples.len(), 2);
        assert_eq!(samples.iter().filter(|s| s[0] > 0.0).count(), 1);
        assert!(samples.iter().all(|s| s[1] > 0.0));
        // A presentation retry or second consumer must reuse both products.
        assert_eq!(gpu.process_source(&second, 5, Some((&first, 1)), true).unwrap(), 3);
        assert!(gpu.flow(&first, &second, 1, 5).unwrap());
        let used = gpu.flow_usage().1;
        assert_eq!(used.searches - baseline.searches, 1);
        assert_eq!(used.nr_inputs - baseline.nr_inputs, 1);
        assert_eq!(gpu.source_times().count(), 0);
        let mut overlay = vec![0; after.len()];
        assert!(
            status(unsafe { hal_gpu_probe_overlay(gpu.handle(), second.slot, overlay_y, overlay.as_mut_ptr()) })
                .unwrap()
        );
        let changed = changed_pixels(&overlay, &after);
        assert!(changed > 0 && changed < format.width as usize / 2, "overlay changed {changed} pixels");
        assert_eq!(after, row(&second));
        // An overlay keeps the shared field alive, while NR explicitly receives zero.
        let third = upload(8);
        gpu.configure_flow(FlowSettings::default(), true, true).unwrap();
        assert_eq!(gpu.process_source(&third, 8, Some((&second, 5)), false).unwrap(), 3);
        let both = gpu.flow_usage().1;
        assert_eq!(both.contexts, baseline.contexts);
        assert_eq!(both.searches, used.searches + 1);
        assert_eq!(both.nr_inputs, used.nr_inputs);
        gpu.configure_flow(FlowSettings::default(), false, false).unwrap();
        let fourth = upload(11);
        assert_eq!(gpu.process_source(&fourth, 11, Some((&third, 8)), false).unwrap(), 2);
        let (active, idle) = gpu.flow_usage();
        assert!(!active);
        assert_eq!(idle.searches, both.searches);
        assert_eq!(idle.nr_inputs, both.nr_inputs);
        eprintln!("DLSS NR backend={backend} scale={percent}% [flow, NR] ms {samples:?}");
        gpu.configure_nr(0, model, NrTuning::default(), &dir, &cache).unwrap();
        let _ = gpu.source_times().count();
    }
    let missing = dir.join("missing-runtime");
    for preset in [NrPreset::A, NrPreset::B] {
        for percent in [50, 100] {
            let render_pair = |real_motion| {
                gpu.configure_flow(FlowSettings::default(), true, true).unwrap();
                gpu.reset_flow_history();
                gpu.configure_nr(percent, NrModel { edition, preset }, NrTuning::default(), &dir, &cache).unwrap();
                let prior = upload(1);
                // FidelityFX treats the first six frames after a reset as scene changes.
                // Prime only the flow history, leaving NR at its first frame.
                let prior_id = 7;
                let original = row(&prior);
                for id in 1..=prior_id {
                    assert!(gpu.flow(&prior, &prior, id - 1, id).unwrap());
                    // Readback waits for the GPU and checks that flow preserved the source.
                    assert_eq!(row(&prior), original);
                }
                let current = upload(5);
                let before = gpu.flow_usage().1;
                assert_eq!(gpu.process_source(&prior, prior_id, None, real_motion).unwrap(), 2);
                let reset_frame = gpu.read_surface(&prior, format);
                let applied =
                    gpu.process_source(&current, prior_id + 1, Some((&prior, prior_id)), real_motion).unwrap();
                assert_eq!(applied, 3);
                let next_frame = gpu.read_surface(&current, format);
                let usage = gpu.flow_usage().1;
                assert_eq!(usage.searches - before.searches, 1);
                assert_eq!(usage.nr_inputs - before.nr_inputs, u64::from(real_motion));
                (reset_frame, next_frame)
            };
            let real = render_pair(true);
            let zero = render_pair(false);
            assert!(real.0 == zero.0, "{preset:?} at {percent}% has inconsistent reset frames");
            assert!(real.1 != zero.1, "{preset:?} at {percent}% ignored motion");
            assert!(real == render_pair(true), "motion replay was not deterministic");
        }
    }
    assert!(gpu.configure_nr(50, model, NrTuning::default(), &missing, &cache).unwrap_err().contains("model missing"));
    for option in NrEdition::ALL {
        let result =
            gpu.configure_nr(50, NrModel { edition: option, preset: NrPreset::B }, NrTuning::default(), &dir, &cache);
        if option.available(supported) {
            assert_eq!(result.unwrap(), option as u32);
        } else {
            assert!(result.unwrap_err().contains("DLSS 5 NR runtime is unavailable on this GPU"));
        }
    }
}

#[test]
#[ignore = "Requires a GeForce RTX 20-50 series adapter and the packaged NR runtimes"]
fn dlss_nr_styles_and_tuning_reach_rendered_pixels() {
    use crate::settings::NrStyle;
    let gpu = Gpu::new(HWND::default()).unwrap();
    let format = VideoFormat {
        width: 640,
        height: 360,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    gpu.set_format(format).unwrap();
    let dir = crate::storage::runtime("dlss-nr");
    let cache = crate::storage::root().join("nr-test-cache");
    let width = format.width as usize;
    let height = format.height as usize;
    let mut buffer = BufferPool::default().buffer(format.byte_len());
    let fixture = std::env::var_os("HALCYON_NR_TEST_NV12").filter(|value| !value.is_empty());
    if let Some(path) = &fixture {
        buffer.bytes.copy_from_slice(&std::fs::read(path).unwrap());
    } else {
        let (y, uv) = buffer.bytes.split_at_mut(width * height);
        for (i, sample) in y.iter_mut().enumerate() {
            let (x, y) = (i % width, i / width);
            *sample = (36 + (x / 4 + y / 3 + 13 * ((x / 12 + y / 9) % 2)) % 180) as u8;
        }
        for (i, chroma) in uv.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let x = (i * 2) % width;
            chroma.copy_from_slice(if x < width / 2 { &[98, 159] } else { &[147, 105] });
        }
    }
    let frame = CaptureFrame {
        format,
        sequence: 1,
        pts: Duration::ZERO,
        arrival: Instant::now(),
        copy_time: Duration::ZERO,
        pixels: Arc::new(buffer),
        file_release: None,
    };
    let texture = gpu.upload(&frame, false).unwrap().unwrap();
    let read = || {
        let mut data = Vec::new();
        let mut row = vec![0; width * 4];
        for y in (3..format.height).step_by(11) {
            assert!(status(unsafe { hal_gpu_read_row(gpu.handle(), texture.slot, y, row.as_mut_ptr()) }).unwrap());
            data.extend_from_slice(&row);
        }
        data
    };
    let source = read();
    let base = NrTuning::default();
    let supported = adapter_options().0;
    for edition in NrEdition::ALL.into_iter().filter(|e| e.available(supported)) {
        let model = NrModel { edition, preset: NrPreset::B };
        let render_model = |preset, tuning| {
            assert_eq!(
                gpu.configure_nr(100, NrModel { edition, preset }, tuning, &dir, &cache).unwrap(),
                edition as u32
            );
            assert_eq!(gpu.process_source(&texture, 1, None, false).unwrap(), 2);
            read()
        };
        let render = |tuning| render_model(NrPreset::B, tuning);
        let default = render(base);
        let classic = render_model(NrPreset::A, base);
        assert!(changed_pixels(&classic, &default) > 0, "A and B produced identical pixels");
        assert_eq!(render(base), default);
        assert_eq!(render_model(NrPreset::A, base), classic);
        // In 0.5.1 the bridge omitted SkinStructureStrength when given -1.0.
        let mut legacy = NrModelParams::new(NrPreset::B, base);
        legacy.skin_structure = -1.0;
        let mut backend = 0;
        status(unsafe {
            hal_gpu_set_nr(
                gpu.handle(),
                100,
                edition as u32,
                &legacy,
                wide(&dir).as_ptr(),
                wide(&cache).as_ptr(),
                &mut backend,
            )
        })
        .unwrap();
        assert_eq!(gpu.process_source(&texture, 1, None, false).unwrap(), 2);
        assert_eq!(changed_pixels(&default, &read()), 0, "legacy NR defaults");
        let natural = render(NrTuning { style: NrStyle::Natural, ..base });
        let cinematic = render(NrTuning { style: NrStyle::Cinematic, ..base });
        let styles = [
            changed_pixels(&default, &natural),
            changed_pixels(&default, &cinematic),
            changed_pixels(&natural, &cinematic),
        ];
        eprintln!("{edition:?} changed pixels (default/natural, default/cinematic, natural/cinematic): {styles:?}");
        assert!(styles.into_iter().all(|count| count > 0));
        assert_eq!(changed_pixels(&render(base), &default), 0, "return to Default");
        for (name, tuning) in [
            ("25% intensity", NrTuning { intensity: 25, ..base }),
            ("zero local tone", NrTuning { local_tone: 0, ..base }),
            ("zero local structure", NrTuning { local_structure: 0, ..base }),
            ("zero skin structure", NrTuning { skin_structure: 0, ..base }),
            ("auto mask off", NrTuning { auto_skin_mask: false, ..base }),
        ] {
            let image = render(tuning);
            let count = changed_pixels(&image, &default);
            eprintln!("{edition:?} {name}: {count} / {} pixels changed", image.len() / 4);
            // A procedural chart need not activate the model's skin detector.
            if fixture.is_some() || !matches!(name, "zero skin structure" | "auto mask off") {
                assert!(count > 0, "{name}");
            }
        }
        assert_eq!(gpu.configure_nr(100, model, NrTuning { intensity: 0, ..base }, &dir, &cache).unwrap(), 0);
        assert_eq!(gpu.process_source(&texture, 1, None, true).unwrap(), 0);
        assert_eq!(changed_pixels(&source, &read()), 0, "zero NR intensity should preserve the source");
        assert_eq!(gpu.flow_usage().1.searches, 0);
    }
}

fn hud_generate(generator: &Memc, a: &Rc<Texture>, b: &Rc<Texture>, phase: f32) -> Texture {
    assert!(generator.submit(a, b, phase).unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some((image, _)) = generator.collect().unwrap() {
            return image;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn hud_dynamic_selects_one_value_only_between_persistent_rails() {
    let adapters = adapters();
    assert!(!adapters.is_empty());
    for adapter in adapters {
        let gpu = Gpu::on_adapter(HWND::default(), adapter.luid).unwrap();
        let draw = |new: bool, frame: bool| {
            let (f, texture) = rgb_test_texture(&gpu, 322, 182, |x, y| {
                // Horizontal number panel and a vertical meter. A matching
                // change outside the panel must stay available to motion search.
                let rail = ((16..160).contains(&x) && (y == 21 || y == 45))
                    || ((80..160).contains(&y) && (x == 221 || x == 245));
                let digit = ((26..=39).contains(&y) || (90..=103).contains(&y)) && x == if new { 88 } else { 82 };
                let meter = (229..237).contains(&x) && (if new { 110 } else { 130 }..145).contains(&y);
                let l = if rail && frame {
                    235
                } else if digit || meter {
                    192
                } else {
                    44
                };
                [l, l, l, 255]
            });
            (f, Rc::new(texture))
        };
        let (f, a) = draw(false, true);
        let (_, b) = draw(true, true);
        let (_, c) = draw(false, false);
        let at = |row: &[u8], x: usize, y: usize| row[4 * (322 * y + x)];
        let generator = gpu.load_memc([161, 91]).unwrap();
        let orig = gpu.read_surface(&b, f);
        let dynamic = crate::settings::Hud { dynamic: true, ..Default::default() };
        gpu.protect_hud(&a, &b, dynamic.flags()).unwrap();
        let clean = gpu.read_input(&b, f, true);
        assert_eq!(at(&clean, 88, 32), 44, "counter was not separated");
        assert_eq!(at(&clean, 88, 96), 192, "unframed detail was locked");
        for phase in [0.25, 0.5, 0.75] {
            let out = gpu.read_surface(&hud_generate(&generator, &a, &b, phase), f);
            let (old, new) = if phase < 0.5 { (192, 44) } else { (44, 192) };
            assert_eq!((at(&out, 82, 32), at(&out, 88, 32)), (old, new), "digit at {phase}");
            assert_eq!(at(&out, 232, 119), new, "meter at {phase}");
        }
        gpu.protect_hud(&b, &c, dynamic.flags()).unwrap();
        assert!(gpu.read_input(&c, f, true) == gpu.read_surface(&c, f), "missing rails must release the region");
        assert_eq!(gpu.read_surface(&b, f), orig);
        gpu.retire_hud();
        eprintln!("Dynamic HUD on {}", adapter.name);
    }
}

// Decode the same clip for all four runs. Read back the actual generator
// inputs and subframes separately so a mask error isn't mistaken for flow.
#[test]
#[ignore = "Requires NVIDIA VFG and target/hud-detail/source.bgra (300 frames at 960x540)"]
fn hud_vfg_fine_detail_clip() {
    use std::io::{Read, Write};
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/hud-detail");
    let label = std::env::var("HALCYON_HUD_STAGE").unwrap_or("vfg".into());
    assert!(label.chars().all(|c| c.is_ascii_alphanumeric()));
    let format = VideoFormat {
        width: 960,
        height: 540,
        rate: Rate { num: 30, den: 1 },
        pixel: PixelFormat::Rgb32,
        full_range: true,
        transfer: Default::default(),
    };
    let gpu = Gpu::new(HWND::default()).unwrap();
    gpu.set_format(format).unwrap();
    let pool = BufferPool::default();
    let mut metrics = Vec::new();
    let effect = load_hud_vfg(&gpu, [format.width, format.height]);
    effect.set_indexed(false); // Medium quality, 2×, as in a fresh VFG profile.
    for flags in [0, 4, 16, 20] {
        effect.reset_history();
        let mut file = std::fs::File::open(dir.join("source.bgra")).unwrap();
        let mut reference = (flags != 0).then(|| std::fs::File::open(dir.join(format!("{label}-0.rgba"))).unwrap());
        let mut original_mid = vec![0u8; 176 * 960 * 4];
        let mut outside = 0u64;
        let mut output =
            std::io::BufWriter::new(std::fs::File::create(dir.join(format!("{label}-{flags}.rgba"))).unwrap());
        let mut prev: Option<Rc<Texture>> = None;
        let mut background = 0u64;
        let mut foreground = 0u64;
        let mut ink = 0u64;
        for seq in 0..300u64 {
            let mut pixels = pool.buffer(format.byte_len());
            file.read_exact(&mut pixels.bytes).unwrap();
            let frame = CaptureFrame {
                file_release: None,
                format,
                sequence: seq,
                pts: format.rate.time(seq),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            };
            let b = Rc::new(gpu.upload(&frame, false).unwrap().unwrap());
            if let Some(a) = prev {
                if flags != 0 {
                    gpu.protect_hud(&a, &b, flags).unwrap();
                }
                // Preserve adjacent frame IDs to exercise VFG input reuse without
                // retaining the full clip in GPU memory.
                let image = super::vfg_output_test::generate_pair(&effect, (&a, seq - 1), (&b, seq), 0.5, 2);
                let mid = gpu.read_surface(&image, format);
                // Only the subtitle band and surrounding scenery are needed for comparison.
                let crop = &mid[350 * 960 * 4..526 * 960 * 4];
                output.write_all(crop).unwrap();
                let changed = |a: &[u8], b: &[u8]| a[..3].iter().zip(b).any(|(x, y)| x.abs_diff(*y) > 10);
                let caption_area = |x, y| (360..600).contains(&x) && (432..475).contains(&y);
                if let Some(reference) = &mut reference {
                    // Include both sides of subtitle transitions in the exclusion area.
                    reference.read_exact(&mut original_mid).unwrap();
                    for (i, (a, b)) in crop.chunks_exact(4).zip(original_mid.chunks_exact(4)).enumerate() {
                        if !caption_area(i % 960, 350 + i / 960) && changed(a, b) {
                            outside += 1;
                        }
                    }
                }
                if flags & 4 != 0 {
                    let orig = gpu.read_surface(&b, format);
                    let clean = gpu.read_input(&b, format, true);
                    for (i, (src, base)) in orig.chunks_exact(4).zip(clean.chunks_exact(4)).enumerate().skip(350 * 960)
                    {
                        let x = i % 960;
                        let y = i / 960;
                        let changed = changed(src, base);
                        let subtitle = (30..178).contains(&seq) || (204..270).contains(&seq);
                        if subtitle && caption_area(x, y) {
                            if src[..3].iter().all(|v| *v > 235) {
                                ink += 1;
                                foreground += u64::from(changed);
                            }
                        } else {
                            background += u64::from(changed);
                        }
                    }
                }
            }
            prev = Some(b);
        }
        output.flush().unwrap();
        gpu.retire_hud();
        eprintln!(
            "HUD flags {flags}: changed scenery {background}, separated white glyphs {foreground}/{ink}, midpoint changes outside text {outside}"
        );
        // A broad increase outside the caption indicates the filters are acting
        // on unrelated edges. The unfiltered midpoints are a control, not ground truth.
        assert!(outside < 120_000, "excessive changes to fine detail with flags {flags}");
        metrics.push((background, foreground, ink));
    }
    assert_eq!(metrics[1], metrics[3]);
    let (background, foreground, ink) = metrics[3];
    assert!(ink > 100_000 && foreground > ink / 2, "lost text coverage");
    assert!(background < 40_000, "misclassified scenery {background}");
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn hud_stabilizes_moving_texture_without_modifying_stills_or_sources() {
    use crate::video::Transfer;
    let adapters = adapters();
    assert!(!adapters.is_empty());
    for adapter in adapters {
        let gpu = Gpu::on_adapter(HWND::default(), adapter.luid).unwrap();
        for transfer in [Transfer::Sdr, Transfer::Pq] {
            let format = VideoFormat {
                width: 322,
                height: 182,
                pixel: PixelFormat::Y210,
                rate: Rate { num: 30, den: 1 },
                full_range: false,
                transfer,
            };
            gpu.set_format(format).unwrap();
            let upload = |sequence| {
                let mut pixels = BufferPool::default().buffer(format.byte_len());
                for row in pixels.bytes.chunks_exact_mut(format.width as usize * 4) {
                    for (pair, chunk) in row.chunks_exact_mut(8).enumerate() {
                        // Subpixel detail flips polarity and loses contrast at
                        // the midpoint. A static copy and a flat fade sit beside it.
                        let (a, b) = match (pair, sequence) {
                            (0..64, 2) => (656u16, 352u16),
                            (128.., 1) => (320, 320),
                            (128.., _) => (640, 640),
                            _ => (288, 720),
                        };
                        for (dst, code) in chunk.chunks_exact_mut(2).zip([a, 512, b, 512]) {
                            dst.copy_from_slice(&(code << 6).to_le_bytes());
                        }
                    }
                }
                let frame = CaptureFrame {
                    file_release: None,
                    format,
                    sequence,
                    pts: format.rate.time(sequence),
                    arrival: Instant::now(),
                    copy_time: Duration::ZERO,
                    pixels: Arc::new(pixels),
                };
                Rc::new(gpu.upload(&frame, true).unwrap().unwrap())
            };
            let a = upload(1);
            let b = upload(2);
            let generator = gpu.load_memc([161, 91]).unwrap();
            let read = |image: &Texture| -> Vec<u32> {
                if format.is_hdr() {
                    gpu.read_hdr_row(image, format.width, true, 0).into_iter().map(|v| v & 1023).collect()
                } else {
                    gpu.read_surface(image, format).chunks_exact(4).take(322).map(|v| u32::from(v[0]) * 4).collect()
                }
            };
            let (first, last) = (read(&a), read(&b));
            let raw = read(&hud_generate(&generator, &a, &b, 0.5));
            let filter = crate::settings::Hud { anti_flicker: true, ..Default::default() };
            gpu.protect_hud(&a, &b, filter.flags()).unwrap();
            let fixed = read(&hud_generate(&generator, &a, &b, 0.5));
            let contrast = |v: &[u32]| v[46].abs_diff(v[47]);
            let energy = |v: &[u32]| {
                let light = |code: u32| {
                    let y = f64::from(code) / 1023.;
                    if format.is_hdr() {
                        let p = y.powf(32. / 2523.);
                        ((p - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * p)).powf(16384. / 2610.)
                    } else {
                        y.powf(2.2)
                    }
                };
                (light(v[46]) + light(v[47])) / 2.
            };
            let target = (energy(&first) + energy(&last)) / 2.;
            let error = |v: &[u32]| (energy(v) / target - 1.).abs();
            eprintln!(
                "{} {transfer:?} midpoint error {:.4} -> {:.4}, contrast {} -> {}",
                adapter.name,
                error(&raw),
                error(&fixed),
                contrast(&raw),
                contrast(&fixed)
            );
            assert!(contrast(&fixed) > contrast(&raw));
            assert!(error(&fixed) < error(&raw));
            assert_eq!(&fixed[160..224], &raw[160..224], "static fine lines");
            assert_eq!(&fixed[284..], &raw[284..], "untextured fade or partial workgroup");
            assert_eq!((read(&a), read(&b)), (first, last));
            gpu.retire_hud();
            assert_eq!(read(&hud_generate(&generator, &a, &b, 0.5)), raw);
        }
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn hud_memc_separates_fixed_marks_restores_and_releases_them() {
    for adapter in adapters() {
        let gpu = Gpu::on_adapter(HWND::default(), adapter.luid).unwrap();
        let draw = |step: usize, subtitles: bool| {
            let (f, t) = rgb_test_texture(&gpu, 320, 180, |x, y| {
                let mark = (x == 28 && (22..40).contains(&y))
                    || (x == 160 && (84..97).contains(&y))
                    || (y == 90 && (154..167).contains(&x))
                    || (subtitles && (144..157).contains(&y) && (x == 122 || x == 130))
                    || (x == 62 + step * 7 && (37..45).contains(&y));
                let l = if mark {
                    244
                } else if ((x + 5 * step) / 5).is_multiple_of(2) {
                    60
                } else {
                    132
                };
                [l, l, l, 255]
            });
            (f, Rc::new(t))
        };
        let sample = |bytes: &[u8], x: usize, y: usize| bytes[(y * 320 + x) * 4];
        let (format, first) = draw(0, true);
        let generator = gpu.load_memc([320, 180]).unwrap();
        let midpoint =
            |a: &Rc<Texture>, b: &Rc<Texture>| gpu.read_surface(&hud_generate(&generator, a, b, 0.5), format);
        for flags in [1, 2, 4, 7, crate::settings::Hud::ALL.flags()] {
            let mut previous = first.clone();
            for step in 1..=5 {
                let (_, current) = draw(step, true);
                gpu.protect_hud(&previous, &current, flags).unwrap();
                if step == 5 {
                    let original = gpu.read_surface(&current, format);
                    let base = gpu.read_input(&current, format, true);
                    assert_eq!(sample(&base, 62 + step * 7, 40), 244, "moving mark");
                    for (x, y, bit) in [(28, 30, 1), (160, 90, 2), (122, 150, 4)] {
                        assert_eq!(sample(&original, x, y), 244, "original was modified");
                        let protected = flags & (bit | 1) != 0;
                        assert_eq!(sample(&base, x, y) < 180, protected, "{} at {x},{y}, mask {flags}", adapter.name);
                    }
                    if flags & 7 == 7 {
                        let out = midpoint(&previous, &current);
                        for (x, y) in [(28, 30), (160, 90), (122, 150)] {
                            assert_eq!(sample(&out, x, y), 244);
                        }
                        let (_, empty) = draw(step + 1, false);
                        gpu.protect_hud(&current, &empty, flags).unwrap();
                        let next = midpoint(&current, &empty);
                        assert!(sample(&next, 122, 150) < 180, "stale subtitle");
                        assert_eq!(gpu.read_surface(&current, format), original);
                        // Retire even when a dispatch is still in flight.
                        gpu.protect_hud(&current, &empty, flags).unwrap();
                        gpu.retire_hud();
                        assert_eq!(gpu.read_input(&current, format, true), original);
                    }
                }
                previous = current;
            }
        }
        eprintln!("HUD detection, release and MEMC on {}", adapter.name);
    }
}

// The same edge of a rocking panel can overlap itself for many frames.
// Neither the HUD pass nor the fast central mark pass should pin its strokes.
#[test]
#[ignore = "Requires NVIDIA VFG. Optionally supply a 3840x2160 YUY2 frame via HALCYON_HUD_PANEL."]
fn hud_vfg_moving_panel() {
    let fixture = std::env::var_os("HALCYON_HUD_PANEL");
    let (w, h) = if fixture.is_some() { (3840usize, 2160usize) } else { (1920, 1080) };
    let f = VideoFormat {
        width: w as u32,
        height: h as u32,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Yuy2,
        full_range: false,
        transfer: Default::default(),
    };
    let source = if let Some(path) = fixture {
        std::fs::read(path).unwrap()
    } else {
        // Light glyphs and a box on a dark menu. Off-centre and central rows.
        let mut data = vec![128u8; f.byte_len()];
        for (i, p) in data.chunks_exact_mut(2).enumerate() {
            let (x, y) = (i % w, i / w);
            let row = (y + x / 16) % 90;
            let col = x % 23;
            let on = (732..1040).contains(&x)
                && (208..695).contains(&y)
                && (row == 4
                    || ((25..51).contains(&row)
                        && (col < 5 || (col < 18 && (row % 9 < 4 || (11..15).contains(&col))))));
            p[0] = if on { 222 } else { 30 };
        }
        data
    };
    assert_eq!(source.len(), f.byte_len());
    let gpu = Gpu::new(HWND::default()).unwrap();
    gpu.set_format(f).unwrap();
    let effect = load_hud_vfg(&gpu, [f.width, f.height]);
    let pool = BufferPool::default();
    let roi = |data: &[u8]| {
        let mut clip = Vec::new();
        for y in h / 5..h * 3 / 5 {
            clip.extend_from_slice(&data[4 * (y * w + w * 35 / 100)..4 * (y * w + w * 55 / 100)]);
        }
        clip
    };
    let diff = |a: &[u8], b: &[u8]| {
        a.chunks_exact(4)
            .zip(b.chunks_exact(4))
            .filter(|(x, y)| x[..3].iter().zip(y.iter()).any(|(i, j)| i.abs_diff(*j) > 10))
            .count()
    };
    let mut control = Vec::new();
    let mut worst = 0;
    for flags in [0, 1, 2, 3] {
        effect.reset_history();
        let mut prev: Option<Rc<Texture>> = None;
        let (mut separated, mut changed) = (0, 0);
        for (index, (dx, dy)) in [
            (0, 0),
            (2, 1),
            (0, 0),
            (2, 1),
            (0, 0),
            (2, 1),
            (0, 0),
            (2, 0),
            (4, 0),
            (6, 0),
            (8, 0),
            (8, 1),
            (8, 2),
            (8, 3),
            (8, 4),
        ]
        .into_iter()
        .enumerate()
        {
            let seq = index as u64;
            let mut pixels = pool.buffer(f.byte_len());
            for (y, row) in pixels.bytes.chunks_exact_mut(w * 2).enumerate() {
                let off = ((y + dy) % h) * w * 2;
                row.copy_from_slice(&source[off..off + w * 2]);
                row.rotate_left(2 * dx);
            }
            let frame = CaptureFrame {
                file_release: None,
                format: f,
                sequence: seq,
                pts: f.rate.time(seq),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            };
            let current = Rc::new(gpu.upload(&frame, false).unwrap().unwrap());
            if let Some(a) = prev {
                if flags != 0 {
                    gpu.protect_hud(&a, &current, flags).unwrap();
                    let original = roi(&gpu.read_surface(&current, f));
                    let clean = roi(&gpu.read_input(&current, f, true));
                    separated += diff(&original, &clean);
                }
                let mid = super::vfg_output_test::generate_pair(&effect, (&a, seq - 1), (&current, seq), 0.5, 2);
                let result = roi(&gpu.read_surface(&mid, f));
                if flags == 0 {
                    control.push(result);
                } else {
                    changed += diff(&result, &control[index - 1]);
                }
            }
            prev = Some(current);
        }
        gpu.retire_hud();
        eprintln!("VFG {w}x{h} flags {flags}: altered input pixels {separated}, changed midpoint pixels {changed}");
        worst = worst.max(separated).max(changed);
    }
    // Allow minor conversion/driver rounding. No element is a fixed overlay here.
    assert!(worst < control.len() * w / 100, "moving text incorrectly protected: {worst}");
}

#[test]
#[ignore = "Requires an NVIDIA adapter and the staged VFG runtime"]
fn hud_vfg_preserves_reticle_through_cached_phases() {
    for flags in [1, 2, 3, crate::settings::Hud::ALL.flags()] {
        check_hud_vfg(flags);
    }
}

fn load_hud_vfg(gpu: &Gpu, size: [u32; 2]) -> super::Vfg {
    let runtime = super::vfg_output_test::runtime_dir();
    let mut loader = gpu.load_vfg(&runtime, size, 1, false, false);
    let start = Instant::now();
    loop {
        if let Some(result) = loader.poll() {
            return result.unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(30));
        thread::sleep(Duration::from_millis(5));
    }
}

fn check_hud_vfg(flags: u32) {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let mut inputs: Vec<Rc<Texture>> = Vec::new();
    let mut originals = Vec::new();
    let mut format = None;
    let warmup = if flags & 1 != 0 { 4 } else { 1 };
    for step in 0..warmup + 2 {
        let (f, frame) = rgb_test_texture(&gpu, 1920, 1080, |x, y| {
            // Exercise the single-pixel exception as well as a multi-pixel mark.
            let center = if flags == 2 { x == 960 && y == 540 } else { x.abs_diff(960) <= 1 && y.abs_diff(540) <= 16 };
            let value = if center || (x == 320 && y.abs_diff(240) <= 16) {
                245
            } else if ((x + 10 * step) / 10).is_multiple_of(2) {
                36
            } else {
                152
            };
            [value, value, value, 255]
        });
        format = Some(f);
        let frame = Rc::new(frame);
        if let Some(previous) = inputs.last() {
            gpu.protect_hud(previous, &frame, flags).unwrap();
        }
        originals.push(gpu.read_surface(&frame, f));
        inputs.push(frame);
    }
    let format = format.unwrap();
    let point = 4 * (540 * 1920 + 960);
    let side = 4 * (240 * 1920 + 320);
    if flags & 2 != 0 {
        assert!(gpu.read_input(&inputs[1], format, true)[point] < 180, "fast central lock");
    }
    for frame in &inputs[warmup..] {
        let base = gpu.read_input(frame, format, true);
        assert!(base[point] < 180);
        assert_eq!(base[side] < 180, flags & 1 != 0, "fixed HUD outside the central region");
    }
    let effect = load_hud_vfg(&gpu, [format.width, format.height]);
    effect.set_indexed(true);
    effect.batch_outputs();
    for phase in [0.25, 0.5, 0.75] {
        let out = super::vfg_output_test::generate_at(&effect, &inputs, warmup, phase, 4);
        let pixels = gpu.read_surface(&out, format);
        assert_eq!(pixels[point], 245, "phase {phase}");
        if flags & 1 != 0 {
            assert_eq!(pixels[side], 245, "fixed HUD at phase {phase}");
        }
        assert_eq!(effect.last_sample().input_reused, phase > 0.25);
        assert_ne!(pixels, originals[warmup]);
        assert_ne!(pixels, originals[warmup + 1]);
    }
    for (i, frame) in inputs.iter().enumerate() {
        assert_eq!(gpu.read_surface(frame, format), originals[i]);
    }
    // A removed overlay must release immediately, even after a cached VFG batch.
    let (_, empty) = rgb_test_texture(&gpu, 1920, 1080, |_, _| [48, 48, 48, 255]);
    gpu.protect_hud(inputs.last().unwrap(), &empty, flags).unwrap();
    let clean = gpu.read_input(&empty, format, true);
    assert_eq!((clean[point], clean[side]), (48, 48));
    let empty = Rc::new(empty);
    let next = super::vfg_output_test::generate_pair(
        &effect,
        (inputs.last().unwrap(), (warmup + 1) as u64),
        (&empty, (warmup + 2) as u64),
        0.5,
        2,
    );
    let released = gpu.read_surface(&next, format);
    assert_eq!(released[point], 48);
    if flags & 1 != 0 {
        assert_eq!(released[side], 48);
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn y210_unpacks_pairs_and_keeps_vertical_chroma_and_ten_bit_luma() {
    use crate::video::Transfer;
    let gpu = Gpu::new(HWND::default()).unwrap();
    let pool = BufferPool::default();
    for transfer in [Transfer::Sdr, Transfer::Pq] {
        let format = VideoFormat {
            width: 4,
            height: 2,
            pixel: PixelFormat::Y210,
            rate: Rate::FPS_60,
            full_range: false,
            transfer,
        };
        gpu.set_format(format).unwrap();
        let mut pixels = pool.buffer(format.byte_len());
        let codes = [64u16, 512, 940, 512, 500, 512, 501, 512, 500, 768, 500, 384, 500, 768, 500, 384];
        for (lane, value) in pixels.bytes.as_chunks_mut::<2>().0.iter_mut().zip(codes) {
            *lane = ((value << 6) | 31).to_le_bytes();
        }
        let frame = CaptureFrame {
            format,
            sequence: 1,
            pts: Duration::ZERO,
            arrival: Instant::now(),
            copy_time: Duration::ZERO,
            file_release: None,
            pixels: Arc::new(pixels),
        };
        let texture = gpu.upload(&frame, true).unwrap().unwrap();
        let raw = gpu.read_surface(&texture, format);
        if transfer == Transfer::Sdr {
            assert_eq!(&raw[..8], &[0, 0, 0, 255, 255, 255, 255, 255]);
            assert!(raw[18] > raw[17] && raw[17] > raw[16]);
        } else {
            assert_ne!(&raw[16..18], &raw[24..26]);
        }
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn native_hdr_p010_chroma_siting_interpolates_and_clamps() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let format = VideoFormat {
        width: 8,
        height: 4,
        rate: Rate::FPS_60,
        pixel: PixelFormat::P010,
        full_range: true,
        transfer: crate::video::Transfer::Pq,
    };
    gpu.set_format(format).unwrap();
    let pool = BufferPool::default();
    let render = |location| {
        let mut pixels = pool.buffer(format.byte_len());
        pixels.color.chroma_location = location;
        for (i, out) in pixels.bytes.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let code = if i < 32 || i % 2 != 0 { 512u16 } else { [480u16, 544, 544, 480][i % 8 / 2] };
            out.copy_from_slice(&(code << 6).to_le_bytes());
        }
        let tex = gpu
            .upload(
                &CaptureFrame {
                    format,
                    sequence: 1,
                    pts: Duration::ZERO,
                    arrival: Instant::now(),
                    copy_time: Duration::ZERO,
                    pixels: Arc::new(pixels),
                    file_release: None,
                },
                true,
            )
            .unwrap()
            .unwrap();
        gpu.read_hdr_row(&tex, 8, true, 0).into_iter().map(|v| (v >> 20) & 1023).collect::<Vec<_>>()
    };
    let left = render(1);
    assert_eq!(left, render(0));
    for (row, expected) in
        [(left, [452, 512, 572, 572, 572, 512, 452, 452]), (render(2), [452, 482, 542, 572, 572, 542, 482, 452])]
    {
        assert!(row.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1), "{row:?}");
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn native_hdr_preserves_p010_and_maps_hlg_and_highlights() {
    use crate::video::Transfer;
    let gpu = Gpu::new(HWND::default()).unwrap();
    let pool = BufferPool::default();
    let render = |transfer, full_range, scene_peak, hdr: bool, display_peak, chroma: [u16; 2]| {
        let format =
            VideoFormat { width: 1024, height: 4, rate: Rate::FPS_60, pixel: PixelFormat::P010, full_range, transfer };
        gpu.set_format(format).unwrap();
        let mut pixels = pool.buffer(format.byte_len());
        pixels.color.matrix = 4;
        pixels.color.primaries = 9;
        pixels.color.scene_peak = scene_peak;
        for (i, out) in pixels.bytes.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let input = if i < 4 * 1024 { (i % 1024) as u16 } else { chroma[i % 2] };
            out.copy_from_slice(&(input << 6).to_le_bytes());
        }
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
                true,
            )
            .unwrap()
            .unwrap();
        gpu.read_hdr_row(&texture, format.width, hdr, display_peak)
    };
    let grey = [512, 512];
    let pq = render(Transfer::Pq, false, 0, true, 600, grey);
    let mut distinct = 0;
    for (i, &v) in pq.iter().enumerate() {
        let code = v & 1023;
        let expected = (((i as f64 - 64.0) / 876.0).clamp(0.0, 1.0) * 1023.0).round() as u32;
        assert!(code.abs_diff(expected) <= 1, "Y={i}: {code} vs {expected}");
        assert_eq!(code, v >> 10 & 1023);
        assert_eq!(code, v >> 20 & 1023);
        if i == 0 || v != pq[i - 1] {
            distinct += 1;
        }
    }
    assert!(distinct > 850, "Only {distinct} grey levels");
    let full = render(Transfer::Pq, true, 0, true, 0, grey);
    assert!(full.iter().enumerate().all(|(i, v)| (v & 1023).abs_diff(i as u32) <= 1));
    let color = render(Transfer::Pq, false, 0, true, 0, [624, 400]);
    for (shift, reference) in [(0, 323u32), (10, 564), (20, 752)] {
        assert!(((color[502] >> shift) & 1023u32).abs_diff(reference) <= 2);
    }
    let mapped = render(Transfer::Pq, false, 4000, true, 600, grey);
    assert_eq!(mapped[400], pq[400]);
    assert!((mapped[850] & 1023).abs_diff(712) <= 2);
    let sdr = render(Transfer::Pq, false, 0, false, 0, grey);
    assert_eq!(sdr[64] & 255, 0);
    assert_eq!(sdr[940] & 255, 255);
    assert!(sdr.windows(2).all(|v| (v[0] & 255) <= (v[1] & 255)));
    assert!((180..=200).contains(&(sdr[509] & 255)));
    let hlg = render(Transfer::Hlg, false, 0, true, 0, grey);
    assert!((hlg[721] & 1023).abs_diff(594) <= 2);
    assert!((hlg[940] & 1023).abs_diff(769) <= 2);
    println!(
        "P010 levels={distinct}, HLG 75%/100% PQ codes={}/{}, SDR 100 nits={}",
        hlg[721] & 1023,
        hlg[940] & 1023,
        sdr[509] & 255
    );
}

#[test]
#[ignore = "Requires a D3D12 adapter and a waitable HWND swap chain"]
fn native_preview_batched_upload_preserves_nv12_pixels_and_timestamps() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows_core::w;

    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    let format = VideoFormat {
        width: 320,
        height: 180,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    let window = Window(unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Vision preview test"),
            WS_POPUP,
            0,
            0,
            320,
            180,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    });
    let gpu = Gpu::new(window.0).unwrap();
    gpu.set_format(format).unwrap();
    let pool = BufferPool::default();
    for (sequence, stage) in [(1, false), (2, true)] {
        let mut pixels = pool.buffer(format.byte_len());
        simulation::draw(&mut pixels.bytes, format, sequence);
        let frame = CaptureFrame {
            format,
            sequence,
            pixels: Arc::new(pixels),
            file_release: None,
            pts: format.rate.time(sequence),
            arrival: Instant::now(),
            copy_time: Duration::ZERO,
        };
        let original = gpu.upload(&frame, stage).unwrap().unwrap();
        let expected = gpu.read_surface(&original, format);
        drop(original);
        let _ = gpu.upload_times(true).next().unwrap();
        let (combined, token) = gpu
            .upload_frame(&frame, stage, WhiteBalance::Off, 1.0, 1.0, false, PreviewDraw::CombinedWithTrace)
            .unwrap()
            .unwrap();
        assert!(token.is_some(), "combined command list was not recorded");
        assert_eq!(changed_pixels(&expected, &gpu.read_surface(&combined, format)), 0);
        let timing = gpu.upload_times(true).next().unwrap();
        assert_eq!(timing.sequence, sequence);
        assert!(timing.completed_qpc != 0 && timing.millis >= timing.cpu_ms);
        assert_eq!(timing.direct_write_ms >= 0.0, !stage && gpu.pool().0 & 2 != 0);
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn switching_upload_paths_reuses_the_slot_and_preserves_pixels() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let pool = BufferPool::default();
    gpu.format(320, 180).unwrap();
    for pixel in PixelFormat::ALL {
        let format = VideoFormat {
            width: 320,
            height: 180,
            rate: Rate::FPS_60,
            pixel,
            full_range: false,
            transfer: Default::default(),
        };
        let read = |sequence, stage| {
            let mut pixels = pool.buffer(format.byte_len());
            simulation::draw(&mut pixels.bytes, format, sequence);
            let texture = gpu
                .upload(
                    &CaptureFrame {
                        file_release: None,
                        format,
                        sequence,
                        pts: format.rate.time(sequence),
                        arrival: Instant::now(),
                        copy_time: Duration::ZERO,
                        pixels: Arc::new(pixels),
                    },
                    stage,
                )
                .unwrap()
                .unwrap();
            assert_eq!(texture.slot, 0);
            let mut row = vec![0; format.width as usize * 4];
            assert!(status(unsafe { hal_gpu_read_row(gpu.handle(), texture.slot, 24, row.as_mut_ptr()) }).unwrap());
            let timing = gpu.upload_times(false).next().unwrap();
            assert_eq!(timing.sequence, sequence);
            if stage {
                assert!(timing.direct_write_ms < 0.0);
            }
            row
        };
        let first = read(1, false);
        assert_ne!(first, read(2, true));
        assert_eq!(first, read(1, true));
        assert_eq!(first, read(1, false));
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn gpu_pool_grows_only_after_repeated_pressure() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let format = VideoFormat {
        width: 128,
        height: 72,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    gpu.format(format.width, format.height).unwrap();
    let mut held = Vec::new();
    let frame = CaptureFrame {
        file_release: None,
        format,
        sequence: 1,
        pts: Duration::ZERO,
        arrival: Instant::now(),
        copy_time: Duration::ZERO,
        pixels: Arc::new(BufferPool::default().buffer(format.byte_len())),
    };
    for _ in 0..8 {
        held.push(gpu.upload(&frame, false).unwrap().unwrap());
    }
    assert!(gpu.upload(&frame, false).unwrap().is_none());
    let (_, first) = gpu.pool();
    assert_eq!(first[0], 8);
    let extra = gpu.upload(&frame, false).unwrap();
    let (_, next) = gpu.pool();
    assert_eq!(next[4], 2);
    assert_eq!(next[0], 8 + u64::from(extra.is_some()));
    assert!(next[0] <= MAX_SLOTS as u64);
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn spatial_algorithms_upscale_and_sharpen_offscreen() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let (format, texture) = rgb_test_texture(&gpu, 127, 71, |x, y| {
        let grey = if x < 12 {
            48
        } else if x >= 115 {
            172
        } else {
            86 + ((x + y / 3) / 4 % 2) as u8 * 54
        };
        [grey, grey, grey, 255]
    });
    let probe = |upscaler: Upscaler, w: u32, h: u32, effects: u32| {
        let mut row = vec![0; w.max(format.width) as usize * 4];
        let mut applied = 0;
        assert!(
            status(unsafe { hal_gpu_probe_video(gpu.handle(), texture.slot, w, h, 0, &mut applied, row.as_mut_ptr()) })
                .unwrap()
        );
        assert_eq!(applied, effects, "{}", gpu.video_error(SPATIAL));
        assert!(row[w as usize * 4..].iter().all(|&byte| byte == 0));
        row.truncate(w as usize * 4);
        assert!(row.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
        assert!(row[0].abs_diff(48) <= 2, "{upscaler:?} {w}×{h} left edge: {}", row[0]);
        assert!(row[row.len() - 4].abs_diff(172) <= 2, "{upscaler:?} {w}×{h} right edge: {}", row[row.len() - 4]);
        row
    };
    let mut native_rows = Vec::new();
    for upscaler in [Upscaler::Fsr1, Upscaler::Nis, Upscaler::Off] {
        let settings = VideoEnhancement { upscaler, ..Default::default() };
        gpu.configure_video(settings, Path::new(""), Path::new("")).unwrap();
        let enabled = if upscaler.spatial() { SPATIAL } else { 0 };
        native_rows.push(probe(upscaler, format.width, format.height, enabled));
        if enabled != 0 {
            let soft = VideoEnhancement { nis_sharpness: 0, fsr_attenuation: 20, ..settings };
            gpu.configure_video(soft, Path::new(""), Path::new("")).unwrap();
            let unsharpened = probe(upscaler, format.width, format.height, enabled);
            assert_ne!(&unsharpened, native_rows.last().unwrap(), "{upscaler:?}");
            let scaled = probe(upscaler, 193, 109, SPATIAL | SPATIAL_UPSCALE);
            gpu.configure_video(settings, Path::new(""), Path::new("")).unwrap();
            assert_ne!(scaled, probe(upscaler, 193, 109, SPATIAL | SPATIAL_UPSCALE));
            probe(upscaler, 383, 215, SPATIAL | SPATIAL_UPSCALE);
            probe(upscaler, 85, 47, SPATIAL);
            assert!(gpu.video_times().any(|[_, _, spatial]| spatial > 0.0));
            if upscaler == Upscaler::Nis {
                for (w, h, flags) in [(format.width, format.height, SPATIAL), (193, 109, SPATIAL | SPATIAL_UPSCALE)] {
                    let expected = probe(upscaler, w, h, flags);
                    let mut seen = 0;
                    for _ in 0..24 {
                        assert_eq!(probe(upscaler, w, h, flags), expected);
                        seen |= match gpu.pool().0 >> 8 {
                            128 => 1,
                            256 => 2,
                            _ => unreachable!(),
                        };
                        assert!(gpu.video_times().any(|[_, _, time]| time > 0.0));
                    }
                    assert_eq!(seen, 3);
                }
            }
        }
    }
    assert_ne!(native_rows[0], native_rows[2]);
    assert_ne!(native_rows[1], native_rows[2]);
}

#[test]
#[ignore = "Requires a D3D12 GPU and the manually imported v1 NGU ZIP"]
fn ngu_offscreen_modes_precision_scaling_and_bypass() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let (format, texture) = rgb_test_texture(&gpu, 127, 71, |x, y| {
        let v = if x < 16 {
            48
        } else if x >= 111 {
            172
        } else {
            64 + ((x + y / 4) / 3 % 2) as u8 * 110
        };
        [v - 30, v, v + 25, 255]
    });
    let probe = |w: u32, h: u32, upscale: bool| {
        let mut row = vec![0; w.max(format.width) as usize * 4];
        let mut applied = 0;
        assert!(
            status(unsafe { hal_gpu_probe_video(gpu.handle(), texture.slot, w, h, 0, &mut applied, row.as_mut_ptr()) })
                .unwrap()
        );
        assert_eq!(applied, if upscale { SPATIAL | SPATIAL_UPSCALE } else { 0 }, "{}", gpu.video_error(SPATIAL));
        assert!(row.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert!(
            row[1].abs_diff(48) <= 4 && row[row.len() - 3].abs_diff(172) <= 4,
            "wrong edges {:?} {:?}",
            &row[..4],
            &row[row.len() - 4..]
        );
        assert!(row[0] > row[1] && row[1] > row[2]);
        row
    };
    // Green samples at x=28..43 on row 71 of the exact 2x image. Computed
    // independently with NGU-ce 0.1.4 ngu::run on the BT.709 luma of the
    // above pattern. Its constant chroma gives G = Y' * 255 - 3.149.
    const REFERENCE: [[u8; 16]; 8] = [
        [48, 47, 46, 48, 58, 68, 67, 61, 76, 109, 157, 176, 174, 168, 159, 135],
        [48, 48, 47, 51, 61, 65, 66, 65, 75, 105, 162, 182, 174, 168, 165, 138],
        [48, 48, 47, 51, 60, 67, 71, 64, 68, 119, 166, 171, 172, 178, 178, 137],
        [48, 48, 48, 51, 58, 68, 70, 60, 68, 115, 166, 173, 172, 175, 177, 135],
        [48, 48, 47, 51, 59, 68, 67, 63, 55, 98, 169, 187, 176, 168, 184, 147],
        [48, 48, 47, 51, 60, 66, 68, 58, 52, 89, 164, 173, 170, 179, 180, 140],
        [48, 48, 47, 51, 58, 65, 68, 53, 46, 105, 166, 173, 169, 175, 186, 137],
        [48, 48, 47, 51, 59, 66, 71, 62, 43, 103, 171, 173, 172, 178, 184, 143],
    ];
    let mut previous = vec![];
    for ngu_mode in 0..=1 {
        for ngu_quality in 1..=4 {
            let mut baseline = vec![];
            for ngu_precision in [2, 1, 0] {
                let settings = VideoEnhancement {
                    upscaler: Upscaler::Ngu,
                    ngu_mode,
                    ngu_quality,
                    ngu_precision,
                    ..Default::default()
                };
                gpu.configure_video(settings, Path::new(""), Path::new("")).unwrap();
                assert_eq!(gpu.video_ready(), SPATIAL, "{}", gpu.video_error(SPATIAL));
                let row = probe(254, 142, true);
                if ngu_precision == 2 {
                    let expected = REFERENCE[(ngu_mode * 4 + ngu_quality - 1) as usize];
                    let green: [u8; 16] = std::array::from_fn(|i| row[(28 + i) * 4 + 1]);
                    assert!(
                        green.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 1),
                        "NGU {ngu_mode}/{ngu_quality} differs from CPU: {green:?} vs {expected:?}"
                    );
                    assert_ne!(row, previous);
                    previous = row.clone();
                    baseline = row;
                } else {
                    assert!(row.iter().zip(&baseline).all(|(&a, &b)| a.abs_diff(b) <= 2));
                }
                probe(195, 109, true);
                probe(383, 215, true);
                probe(127, 71, false);
                probe(85, 47, false);
            }
        }
    }
    gpu.configure_video(VideoEnhancement::default(), Path::new(""), Path::new("")).unwrap();
    assert_eq!(gpu.video_ready(), 0);
}

#[test]
#[ignore = "Requires an NVIDIA RTX adapter and the RTX Video SDK runtime"]
fn rtx_video_applies_each_quality_and_hdr_control_offscreen() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    const WIDTH: u32 = 1280;
    let (format, texture) = rgb_test_texture(&gpu, WIDTH, 720, |index, _| {
        let luma = (index * 255 / (WIDTH as usize - 1)) as u8;
        let detail = ((index / 8) % 2 * 32) as u8;
        [luma / 2, luma.saturating_add(detail), luma, 255]
    });
    let target = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
    let libraries = crate::storage::runtime("rtx-video");
    let cache = target.join("rtx-video-probe");
    assert!(vsr_supported(&libraries, &cache), "VSR preflight failed on the RTX test adapter");
    let mut settings = VideoEnhancement { upscaler: Upscaler::Vsr, hdr: true, ..Default::default() };
    gpu.configure_video(settings, &libraries, &cache).unwrap();
    let started = Instant::now();
    while gpu.video_ready() != VSR | HDR {
        let errors = [gpu.video_error(VSR), gpu.video_error(HDR)];
        assert!(errors.iter().all(String::is_empty), "{errors:?}");
        assert!(started.elapsed() < Duration::from_secs(15), "RTX Video initialization timed out.");
        thread::sleep(Duration::from_millis(5));
    }
    let probe = |width: u32, height: u32, effects: u32| {
        let mut row = vec![0; width as usize * 4];
        let mut applied = 0;
        assert!(
            status(unsafe {
                hal_gpu_probe_video(
                    gpu.handle(),
                    texture.slot,
                    width,
                    height,
                    u32::from(effects & HDR != 0),
                    &mut applied,
                    row.as_mut_ptr(),
                )
            })
            .unwrap()
        );
        assert_eq!(applied, effects, "{:?}", [gpu.video_error(VSR), gpu.video_error(HDR)]);
        assert!(row.as_chunks::<4>().0.iter().any(|pixel| pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0));
        row
    };
    let mut results = Vec::new();
    for quality in 1..=4 {
        settings.quality = quality;
        gpu.configure_video(settings, &libraries, &cache).unwrap();
        results.push(probe(1920, 1080, VSR));
    }
    assert_ne!(results.first(), results.last(), "VSR levels 1 and 4 rendered the same row.");
    probe(1920, 1080, VSR | HDR);
    settings.vsr_model = VsrModel::HighBitrate;
    let mut high_bitrate_rows = Vec::new();
    for quality in 1..=4 {
        settings.quality = quality;
        gpu.configure_video(settings, &libraries, &cache).unwrap();
        let row = probe(1920, 1080, VSR);
        assert!(row != results[quality as usize - 1], "High-Bitrate and Standard matched at quality {quality}");
        high_bitrate_rows.push(row);
    }
    assert!(high_bitrate_rows.first() != high_bitrate_rows.last(), "High-Bitrate tiers 1 and 4 matched");
    probe(1920, 1080, VSR | HDR);
    let mut original = vec![0; format.width as usize * 4];
    assert!(
        status(unsafe { hal_gpu_read_row(gpu.handle(), texture.slot, format.height / 2, original.as_mut_ptr()) })
            .unwrap()
    );
    assert!(probe(format.width, format.height, VSR) != original, "High-Bitrate did not enhance at source size");
    probe(1600, 900, VSR);
    settings.vsr_model = VsrModel::Standard;
    gpu.configure_video(settings, &libraries, &cache).unwrap();
    assert!(probe(1920, 1080, VSR) == results[3], "Switching back to Standard did not restore tier 4");
    settings.upscaler = Upscaler::Fsr1;
    gpu.configure_video(settings, &libraries, &cache).unwrap();
    probe(1920, 1080, SPATIAL | SPATIAL_UPSCALE | HDR);
    settings.upscaler = Upscaler::Off;
    gpu.configure_video(settings, &libraries, &cache).unwrap();
    let baseline = probe(format.width, format.height, HDR);
    for config in [
        VideoEnhancement { auto_peak: false, peak: 1400, ..settings },
        VideoEnhancement { middle_gray: 85, ..settings },
        VideoEnhancement { contrast: 60, ..settings },
        VideoEnhancement { saturation: -80, ..settings },
    ] {
        gpu.configure_video(config, &libraries, &cache).unwrap();
        let changed = probe(format.width, format.height, HDR);
        assert_ne!(changed, baseline, "Unchanged HDR row for {config:?}");
    }
}

#[test]
#[ignore = "Requires RTX HDR, a D3D12 device and the manually imported NGU ZIP"]
fn ngu_and_rtx_hdr_timing_offscreen() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let (_, texture) =
        rgb_test_texture(&gpu, 1920, 1080, |x, y| [(x / 9) as u8, (y / 5) as u8, ((x + y) / 14) as u8, 255]);
    let target = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
    let settings = VideoEnhancement { upscaler: Upscaler::Ngu, hdr: true, ..Default::default() };
    gpu.configure_video(settings, &crate::storage::runtime("rtx-video"), &target.join("rtx-video-probe")).unwrap();
    let start = Instant::now();
    while gpu.video_ready() != SPATIAL | HDR {
        let errors = [gpu.video_error(SPATIAL), gpu.video_error(HDR)];
        assert!(errors.iter().all(String::is_empty), "{errors:?}");
        assert!(start.elapsed() < Duration::from_secs(15), "NGU + RTX HDR initialization timed out");
        thread::sleep(Duration::from_millis(5));
    }
    let mut sdr = vec![];
    for hdr in [false, true] {
        let mut row = vec![0; 3840 * 4];
        let mut samples = Vec::new();
        for n in 0..132 {
            let mut applied = 0;
            assert!(
                status(unsafe {
                    hal_gpu_probe_video(
                        gpu.handle(),
                        texture.slot,
                        3840,
                        2160,
                        hdr.into(),
                        &mut applied,
                        row.as_mut_ptr(),
                    )
                })
                .unwrap()
            );
            assert_eq!(applied, SPATIAL | SPATIAL_UPSCALE | if hdr { HDR } else { 0 });
            for [_, h, s] in gpu.video_times() {
                assert!(s > 0.0 && (h > 0.0) == hdr);
                if n >= 12 {
                    samples.push([s, h, s + h.max(0.0)]);
                }
            }
        }
        assert_eq!(samples.len(), 120);
        assert!(row.as_chunks::<4>().0.iter().any(|p| p[..3] != [0; 3]));
        if !hdr {
            sdr = row.clone();
        } else {
            assert_ne!(sdr, row);
        }
        for (i, label) in ["NGU", "HDR", "total"].into_iter().enumerate() {
            if i == 1 && !hdr {
                continue;
            }
            samples.sort_by(|a, b| a[i].total_cmp(&b[i]));
            eprintln!(
                "1080p -> 4K HDR={hdr} {label} GPU ms P50 {:.3} P95 {:.3}",
                (samples[59][i] + samples[60][i]) * 0.5,
                samples[113][i]
            );
        }
    }
}

#[test]
#[ignore = "Requires an NVIDIA adapter and the bundled VFG runtime"]
fn vfg_pq_preserves_ten_bits_motion_and_scene_light() {
    check_vfg_pq(false, false);
}

#[test]
#[ignore = "Requires an NVIDIA adapter and the staged VFG runtime"]
fn vfg_indexed_pq_preserves_ten_bits_motion_and_scene_light() {
    check_vfg_pq(true, false);
}

#[test]
#[ignore = "Requires an NVIDIA adapter and the staged VFG runtime"]
fn vfg_cached_4k_pq_preserves_ten_bits_motion_and_scene_light() {
    check_vfg_pq(true, true);
}

fn check_vfg_pq(indexed: bool, full_4k: bool) {
    use crate::video::Transfer;
    let gpu = Gpu::new(HWND::default()).unwrap();
    let (width, height) = if full_4k { (3840, 2160) } else { (1920, 1080) };
    let format = VideoFormat {
        width,
        height,
        rate: Rate::FPS_60,
        pixel: PixelFormat::P010,
        full_range: false,
        transfer: Transfer::Pq,
    };
    gpu.set_format(format).unwrap();
    let pool = BufferPool::default();
    let upload = |sequence, dx: usize, peak| {
        let mut pixels = pool.buffer(format.byte_len());
        pixels.color.matrix = 4;
        pixels.color.primaries = 9;
        pixels.color.scene_peak = peak;
        let width = format.width as usize;
        let (luma, chroma) = pixels.bytes.split_at_mut(width * format.height as usize * 2);
        for row in luma.chunks_exact_mut(width * 2) {
            for (x, dst) in row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let y = if (1250 + dx..1450 + dx).contains(&x) {
                    845
                } else if x < 1024 {
                    64 + x * 876 / 1024
                } else if x >= 1664 {
                    400
                } else {
                    192
                };
                dst.copy_from_slice(&((y as u16) << 6).to_le_bytes());
            }
        }
        for row in chroma.chunks_exact_mut(width * 2) {
            for (x, uv) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (u, v) = if x * 2 >= 1664 { (404u16, 684u16) } else { (512, 512) };
                uv[..2].copy_from_slice(&(u << 6).to_le_bytes());
                uv[2..].copy_from_slice(&(v << 6).to_le_bytes());
            }
        }
        gpu.upload(
            &CaptureFrame {
                file_release: None,
                format,
                sequence,
                pts: format.rate.time(sequence),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            },
            true,
        )
        .unwrap()
        .unwrap()
    };
    let a = Rc::new(upload(1, 0, 4000));
    let b = Rc::new(upload(2, 32, 800));
    let runtime = super::vfg_output_test::runtime_dir();
    let mut loader = gpu.load_vfg(&runtime, [format.width, format.height], 1, true, true);
    let began = Instant::now();
    let effect = loop {
        if let Some(result) = loader.poll() {
            break result.unwrap();
        }
        assert!(began.elapsed() < Duration::from_secs(30));
        thread::sleep(Duration::from_millis(5));
    };
    effect.set_indexed(indexed);
    let generate = |fraction, multiplier| {
        assert!(effect.submit(&a, &b, 1, 2, fraction, multiplier).unwrap());
        let start = Instant::now();
        loop {
            if let Some((frame, _)) = effect.collect().unwrap() {
                break frame;
            }
            assert!(start.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(1));
        }
    };
    let original = gpu.read_hdr_row(&a, format.width, true, 0);
    let mut centers = Vec::new();
    assert!((original[1800] & 1023) > (original[1800] >> 20 & 1023) + 250);
    let sdr = gpu.read_hdr_row(&a, format.width, false, 0);
    for (fraction, multiplier) in [(0.25, 4), (1.0 / 3.0, 3), (0.5, 4), (2.0 / 3.0, 3), (0.75, 4)] {
        let generated = generate(fraction, multiplier);
        let sample = effect.last_sample();
        let reused = indexed && !centers.is_empty();
        assert_eq!(sample.indexed, indexed);
        assert_eq!(sample.features_reused, reused);
        assert_eq!(sample.input_reused, !centers.is_empty());
        assert!(sample.gpu_ms > 0.0);
        let row = gpu.read_hdr_row(&generated, format.width, true, 0);
        let mapped = gpu.read_hdr_row(&generated, format.width, true, 600);
        let levels = row[..1000].iter().map(|v| v & 1023).collect::<std::collections::HashSet<_>>().len();
        let bar = (1150..1600).filter(|&x| (row[x] & 1023) > 650).collect::<Vec<_>>();
        let center = bar.iter().sum::<usize>() as f32 / bar.len() as f32;
        let mad =
            row[..1000].iter().zip(&original).map(|(a, b)| (a & 1023).abs_diff(b & 1023)).sum::<u32>() as f32 / 1000.;
        println!(
            "PQ t={fraction}, levels={levels}, center={center}, ramp MAD={mad}, highlight={} mapped={}",
            row[1350] & 1023,
            mapped[1350] & 1023
        );
        assert!(levels > 500 && mad < 5.0, "VFG lost the PQ ramp");
        for shift in [0, 10, 20] {
            let channel = |color: u32| (color >> shift) & 1023u32;
            assert!(channel(row[1800]).abs_diff(channel(original[1800])) <= 5, "PQ channel mismatch");
        }
        let fallback = gpu.read_hdr_row(&generated, format.width, false, 0);
        assert!((fallback[520] & 255).abs_diff(sdr[520] & 255) <= 4);
        assert!((mapped[1350] & 1023).abs_diff(712) <= 4, "Missing scene mapping");
        assert!(center > 1349.5 && center < 1381.5);
        centers.push(center);
    }
    assert!(centers.windows(2).all(|p| p[1] > p[0]));
    assert_eq!(original, gpu.read_hdr_row(&a, format.width, true, 0));
}

#[test]
#[ignore = "Requires an NVIDIA adapter and the bundled VFG runtime"]
fn vfg_interpolates_distinct_4k_frames() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    let format = VideoFormat {
        width: 3840,
        height: 2160,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    gpu.format(format.width, format.height).unwrap();
    let pool = BufferPool::default();
    let upload = |sequence| {
        let mut pixels = pool.buffer(format.byte_len());
        simulation::draw(&mut pixels.bytes, format, sequence);
        gpu.upload(
            &CaptureFrame {
                file_release: None,
                format,
                sequence,
                pts: format.rate.time(sequence),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            },
            false,
        )
        .unwrap()
        .unwrap()
    };
    let row = |texture: &Texture| {
        let mut bytes = vec![0; format.width as usize * 4];
        status(unsafe { hal_gpu_read_row(gpu.handle(), texture.slot, format.height / 2, bytes.as_mut_ptr()) }).unwrap();
        bytes
    };
    let a = Rc::new(upload(1));
    let b = Rc::new(upload(5));
    let first = row(&a);
    let last = row(&b);
    assert_ne!(first, last);
    let runtime = super::vfg_output_test::runtime_dir();
    for (quality, indexed) in [(0, false), (1, false), (2, false), (0, true), (1, true), (2, true)] {
        let mut loader = gpu.load_vfg(&runtime, [format.width, format.height], quality, false, false);
        let began = Instant::now();
        let effect = loop {
            if let Some(result) = loader.poll() {
                break result.unwrap();
            }
            assert!(began.elapsed() < Duration::from_secs(20), "VFG model load timed out");
            thread::sleep(Duration::from_millis(5));
        };
        effect.set_indexed(indexed);
        for (i, (fraction, multiplier)) in
            [(0.25, 4), (1.0 / 3.0, 3), (0.5, 4), (2.0 / 3.0, 3), (0.75, 4), (0.25, 4)].into_iter().enumerate()
        {
            if i == 5 {
                effect.reset_history();
            }
            assert!(effect.submit(&a, &b, 1, 5, fraction, multiplier).unwrap());
            assert!(!effect.submit(&a, &b, 1, 5, fraction, multiplier).unwrap());
            let began = Instant::now();
            let frame = loop {
                if let Some((frame, _)) = effect.collect().unwrap() {
                    break frame;
                }
                assert!(began.elapsed() < Duration::from_secs(3), "VFG frame timed out");
                thread::sleep(Duration::from_millis(1));
            };
            let result = row(&frame);
            assert!(result.iter().any(|&byte| byte != 0));
            assert_ne!(result, first, "VFG repeated the previous frame at {fraction}");
            assert_eq!(effect.last_sample().indexed, indexed);
            assert_eq!(effect.last_sample().input_reused, (1..5).contains(&i));
            assert_eq!(effect.last_sample().gpu_ms, 0.0);
            assert_ne!(result, last, "VFG repeated the current frame at {fraction}");
        }
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn optical_flow_filter_preserves_edges_and_rejects_bad_matches() {
    let gpu = Gpu::new(HWND::default()).unwrap();
    for (provider, grid, preset) in [
        (FlowProvider::Nvofa, 4.0, FlowPreset::Low),
        (FlowProvider::FidelityFx, 8.0, FlowPreset::Low),
        (FlowProvider::FidelityFx, 8.0, FlowPreset::Medium),
        (FlowProvider::FidelityFx, 8.0, FlowPreset::High),
    ] {
        let mut values = [f32::NAN; 5];
        assert!(status(unsafe { hal_flow_filter_probe(gpu.handle(), provider, preset, values.as_mut_ptr()) }).unwrap());
        let [left, right, mismatch, costly, border] = values;
        eprintln!("Optical flow {provider:?} {preset:?} edge, mismatch, cost, partial block = {values:?}");
        if provider == FlowProvider::FidelityFx && preset == FlowPreset::Low {
            assert_eq!([left, right, mismatch], [3.5, 4.5, 4.5]);
            continue;
        }
        assert!(left.abs() < 0.1 && (right - grid).abs() < 0.1);
        assert!(mismatch.abs() < 0.1);
        // The same flat region with no cost information retains bilinear interpolation.
        if preset == FlowPreset::High {
            assert!(costly > 0.0 && costly < grid);
        } else {
            let expected = if provider == FlowProvider::Nvofa { 0.0 } else { grid * 0.5 + 0.5 };
            assert!((costly - expected).abs() < 0.15);
        }
        assert_eq!(border, -grid);
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter with shader model 6.2"]
fn memc_moves_a_4k_texture_halfway_on_both_presets() {
    use crate::settings::MemcPreset;
    let adapter = adapters().into_iter().min_by_key(|gpu| !gpu.name.contains("UHD Graphics 770")).unwrap();
    let gpu = Gpu::on_adapter(HWND::default(), adapter.luid).unwrap();
    let format = VideoFormat {
        width: 3840,
        height: 2160,
        rate: Rate { num: 30, den: 1 },
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: crate::video::Transfer::Sdr,
    };
    gpu.set_format(format).unwrap();
    let pool = BufferPool::default();
    let upload = |sequence, dx: u32| {
        let mut pixels = pool.buffer(format.byte_len());
        let (luma, chroma) = pixels.bytes.split_at_mut((format.width * format.height) as usize);
        chroma.fill(128);
        for (y, row) in luma.chunks_exact_mut(format.width as usize).enumerate() {
            for (x, pixel) in row.iter_mut().enumerate() {
                let a = (x as u32).saturating_sub(dx) / 8;
                let b = y as u32 / 8;
                let h = a.wrapping_mul(0x9e3779b9).wrapping_add(b.wrapping_mul(0x85ebca6b));
                let h = (h ^ (h >> 16)).wrapping_mul(0x7feb352d);
                *pixel = 32 + ((h >> 11) % 192) as u8;
            }
        }
        Rc::new(
            gpu.upload(
                &CaptureFrame {
                    file_release: None,
                    format,
                    sequence,
                    pts: format.rate.time(sequence),
                    arrival: Instant::now(),
                    copy_time: Duration::ZERO,
                    pixels: Arc::new(pixels),
                },
                false,
            )
            .unwrap()
            .unwrap(),
        )
    };
    let row = |texture: &Texture| {
        let mut bytes = vec![0u8; format.width as usize * 4];
        assert!(
            status(unsafe { hal_gpu_read_row(gpu.handle(), texture.slot, format.height / 2, bytes.as_mut_ptr()) })
                .unwrap()
        );
        bytes
    };
    let originals = [upload(0, 0), upload(1, 16), upload(2, 32)];
    let first = row(&originals[0]);
    for preset in MemcPreset::ALL {
        let generator = gpu.load_memc(preset.guide(format.width, format.height)).unwrap();
        for (index, pair) in originals.windows(2).enumerate() {
            assert!(generator.submit(&pair[0], &pair[1], 0.5).unwrap());
            let deadline = Instant::now() + Duration::from_secs(3);
            let result = loop {
                if let Some((texture, _)) = generator.collect().unwrap() {
                    break row(&texture);
                }
                assert!(Instant::now() < deadline, "MEMC did not complete");
                thread::sleep(Duration::from_millis(1));
            };
            let dx = 8 + 16 * index;
            let error = |shift| {
                (128..3712usize).map(|x| result[x * 4].abs_diff(first[(x - shift) * 4]) as f64).sum::<f64>() / 3584.0
            };
            eprintln!("{} {preset:?} pair {index} error {}", adapter.name, error(dx));
            assert!(error(dx) < 4.0 && error(dx - 8) > 20.0 && error(dx + 8) > 20.0);
        }
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter with shader model 6.2"]
fn memc_tracks_fast_diagonal_motion_under_a_static_overlay_at_1440p() {
    use crate::settings::MemcPreset;
    let adapter = adapters().into_iter().min_by_key(|gpu| !gpu.name.contains("UHD Graphics 770")).unwrap();
    let gpu = Gpu::on_adapter(HWND::default(), adapter.luid).unwrap();
    // Hide the real middle frame from the generator. Include a fine fixed
    // overlay and a pan much wider than one search block in both axes.
    let frame = |phase: i32| {
        rgb_test_texture(&gpu, 2560, 1440, |x, y| {
            let fixed = (900..1600).contains(&x) && y >= 1000;
            let x = (x as i32 + 4000 - if fixed { 0 } else { phase * 85 }) as u32;
            let y = (y as i32 + 4000 - if fixed { 0 } else { phase * 23 }) as u32;
            let value = if fixed { simulation::pan_luma(x * 2, y * 2) } else { simulation::pan_luma(x, y) };
            [value, value, value, 255]
        })
    };
    let (format, a) = frame(-1);
    let (_, b) = frame(1);
    let (a, b) = (Rc::new(a), Rc::new(b));
    let truth = gpu.read_surface(&frame(0).1, format);
    let left = gpu.read_surface(&a, format);
    let right = gpu.read_surface(&b, format);
    for preset in MemcPreset::ALL {
        let generator = gpu.load_memc(preset.guide(format.width, format.height)).unwrap();
        let middle = gpu.read_surface(&hud_generate(&generator, &a, &b, 0.5), format);
        let mut error = 0u64;
        let mut blend_error = 0u64;
        let mut overlay_error = 0u64;
        for y in 32..1408 {
            for x in 100..2460 {
                let i = 4 * (y * 2560 + x);
                let delta = middle[i].abs_diff(truth[i]) as u64;
                if (960..1540).contains(&x) && y >= 1050 {
                    overlay_error += delta;
                }
                error += delta;
                blend_error += left[i].midpoint(right[i]).abs_diff(truth[i]) as u64;
            }
        }
        eprintln!(
            "{} {preset:?} midpoint MAE {:.2}, blend {:.2}",
            adapter.name,
            error as f64 / (1376. * 2360.),
            blend_error as f64 / (1376. * 2360.)
        );
        assert!(error * 3 < blend_error);
        assert!(overlay_error < (1540 - 960) * (1408 - 1050));
        // The previous right image is now the left image. Reuse all its
        // pyramid levels without carrying motion over into a static pair.
        let held = gpu.read_surface(&hud_generate(&generator, &b, &b, 0.5), format);
        assert!(held.iter().zip(&right).all(|(a, b)| a.abs_diff(*b) <= 1));
    }
}

#[test]
#[ignore = "Requires NVOFA and FidelityFX optical flow"]
fn optical_flow_vendor_presets_and_scales() {
    for hdr in [false, true] {
        verify_flow(hdr, &[FlowProvider::Nvofa, FlowProvider::FidelityFx]);
    }
}

#[test]
#[ignore = "Requires a D3D12 hardware adapter"]
fn optical_flow_dis_presets_and_scales() {
    for hdr in [false, true] {
        verify_flow(hdr, &[FlowProvider::Dis]);
    }
}

fn verify_flow(hdr: bool, providers: &[FlowProvider]) {
    use crate::video::Transfer;
    let gpu = Gpu::new(HWND::default()).unwrap();
    let format = VideoFormat {
        width: 1920,
        height: 1080,
        rate: Rate::FPS_60,
        pixel: if hdr { PixelFormat::P010 } else { PixelFormat::Nv12 },
        full_range: false,
        transfer: if hdr { Transfer::Pq } else { Transfer::Sdr },
    };
    gpu.set_format(format).unwrap();
    let pool = BufferPool::default();
    let upload = |sequence, dx: u32, dy: u32| {
        let mut pixels = pool.buffer(format.byte_len());
        let stride = format.pixel.bytes_per_pixel();
        let (luma, chroma) = pixels.bytes.split_at_mut((format.width * format.height) as usize * stride);
        if hdr {
            for uv in chroma.as_chunks_mut::<2>().0 {
                uv.copy_from_slice(&(512u16 << 6).to_le_bytes());
            }
        } else {
            chroma.fill(128);
        }
        for y in 0..format.height {
            for x in 0..format.width {
                let a = x.saturating_sub(dx) / 6;
                let b = y.saturating_sub(dy) / 6;
                let mut pattern = a.wrapping_mul(0x9e3779b9).wrapping_add(b.wrapping_mul(0x85ebca6b));
                pattern = (pattern ^ (pattern >> 16)).wrapping_mul(0x7feb352d);
                pattern = (pattern ^ (pattern >> 15)).wrapping_mul(0x846ca68b);
                let value = 32 + (((pattern ^ (pattern >> 16)) >> 11) % 192) as u8;
                let index = (y * format.width + x) as usize * stride;
                if hdr {
                    luma[index..index + 2].copy_from_slice(&((value as u16) << 8).to_le_bytes());
                } else {
                    luma[index] = value;
                }
            }
        }
        gpu.upload(
            &CaptureFrame {
                file_release: None,
                format,
                sequence,
                pts: format.rate.time(sequence),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            },
            false,
        )
        .unwrap()
        .unwrap()
    };
    let previous = upload(1, 0, 0);
    let current = upload(2, 16, 12);
    for &provider in providers {
        for preset in FlowPreset::ALL {
            for scale in FlowScale::ALL {
                let mut probe = FlowProbe::default();
                assert!(
                    status(unsafe {
                        hal_flow_probe(gpu.handle(), provider, preset, scale, previous.slot, current.slot, &mut probe)
                    })
                    .unwrap()
                );
                eprintln!("Optical flow HDR={hdr} {provider:?} {preset:?} {scale:?} {probe:?}");
                let divisor = scale as u32 as f32;
                for (motion, sign) in [(probe.forward, -1.0), (probe.reverse, 1.0)] {
                    assert!(
                        (motion[0] - sign * 16.0 / divisor).abs() <= 2.0
                            && (motion[1] - sign * 12.0 / divisor).abs() <= 2.0,
                        "Unexpected motion from {provider:?} {preset:?} {scale:?}, got {motion:?}"
                    );
                }
            }
        }
    }
}
