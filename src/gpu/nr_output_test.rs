use super::*;
use crate::{
    settings::{FlowProvider, NrEdition},
    simulation,
    video::{BufferPool, PixelFormat, Rate, Transfer, VideoFormat},
};
use std::{sync::Arc, time::Instant};

unsafe extern "C" {
    fn hal_gpu_test_texture_bytes(gpu: *mut c_void) -> u64;
    fn hal_gpu_nr_reference(gpu: *mut c_void, reference: u32);
}

#[test]
#[ignore = "Compares complete NR sequences on a compatible RTX GPU, including shared optical flow"]
fn dlss_nr_exact_gpu_paths() {
    let runtime = crate::storage::runtime("dlss-nr");
    let cache = crate::storage::root().join("nr-test-cache");
    let pool = BufferPool::default();
    let large = std::env::var_os("HALCYON_NR_BENCH").is_some();
    for (hdr, scale, flow, preset) in [
        (false, 50, Some(FlowProvider::FidelityFx), NrPreset::B),
        (false, 50, Some(FlowProvider::Nvofa), NrPreset::B),
        (false, 100, None, NrPreset::B),
        (true, 100, None, NrPreset::A),
        (true, 75, Some(FlowProvider::FidelityFx), NrPreset::B),
        (false, 100, Some(FlowProvider::Dis), NrPreset::A),
    ] {
        let (width, height) = if large && scale == 50 {
            (3840, 2160)
        } else if large {
            (1920, 1080)
        } else {
            (960, 540)
        };
        let format = VideoFormat {
            width,
            height,
            rate: Rate::FPS_60,
            full_range: false,
            pixel: if hdr { PixelFormat::P010 } else { PixelFormat::Nv12 },
            transfer: if hdr { Transfer::Pq } else { Transfer::Sdr },
        };
        let mut original = Vec::new();
        let count = if large { 40 } else { 11 };
        let mut baseline = 0;
        for reference in [true, false] {
            let gpu = Gpu::new(HWND::default()).unwrap();
            unsafe {
                hal_gpu_nr_reference(gpu.handle(), reference.into());
            }
            gpu.set_format(format).unwrap();
            let model = NrModel { edition: NrEdition::Compatible, preset };
            assert_eq!(gpu.configure_nr(scale, model, NrTuning::default(), &runtime, &cache).unwrap(), 2);
            let settings =
                FlowSettings { enabled: flow.is_some(), provider: flow.unwrap_or_default(), ..Default::default() };
            gpu.configure_flow(settings, settings.enabled, false).unwrap();
            let mut previous = None;
            let mut nr_ms = vec![];
            let mut flow_ms = vec![];
            for step in 0..count {
                let mut data = pool.buffer(format.byte_len());
                if hdr {
                    data.color.primaries = 9;
                    data.color.matrix = 4;
                    data.color.scene_peak = 1200;
                }
                let sequence = step + 1;
                simulation::draw(&mut data.bytes, format, 16 + step * 2);
                let input = CaptureFrame {
                    format,
                    sequence,
                    pts: format.rate.time(sequence),
                    arrival: Instant::now(),
                    file_release: None,
                    copy_time: Duration::ZERO,
                    pixels: Arc::new(data),
                };
                let texture = gpu.upload(&input, false).unwrap().unwrap();
                let prior = previous.as_ref().map(|t| (t, step));
                let used = gpu.process_source(&texture, sequence, prior, settings.enabled).unwrap();
                assert_eq!(used, 2 + u32::from(step > 0 && settings.enabled));
                let image = gpu.read_surface(&texture, format);
                if !large || step == 0 || step == 9 || step == count - 1 {
                    if reference {
                        original.push((step, image));
                    } else {
                        let expected = &original.iter().find(|(id, _)| *id == step).unwrap().1;
                        assert!(
                            image == *expected,
                            "NR pixel mismatch: hdr={hdr} scale={scale} {flow:?} {preset:?} step={step}"
                        );
                    }
                }
                let [motion, nr] = gpu.source_times().next().unwrap();
                if step >= 6 {
                    assert!(nr > 0.0);
                    nr_ms.push(nr);
                    flow_ms.push(motion.max(0.0));
                }
                previous = Some(texture);
            }
            let bytes = unsafe { hal_gpu_test_texture_bytes(gpu.handle()) };
            if reference {
                baseline = bytes;
            } else {
                assert!(bytes <= baseline);
                println!("Committed D3D12 texture allocations saved: {:.2} MiB", (baseline - bytes) as f64 / 1048576.0);
            }
            nr_ms.sort_by(f64::total_cmp);
            flow_ms.sort_by(f64::total_cmp);
            let i = nr_ms.len() / 2;
            println!(
                "NR {width}x{height} {scale}% hdr={hdr} {preset:?} {flow:?} reference={reference} P50 nr={:.3} flow={:.3} ms",
                nr_ms[i], flow_ms[i]
            );
        }
    }
}
