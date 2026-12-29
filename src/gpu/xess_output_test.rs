use super::*;
use crate::{
    settings::FlowProvider,
    simulation,
    video::{BufferPool, PixelFormat, Rate, VideoFormat},
};
use std::{ptr, sync::Arc, time::Instant};
use windows::Win32::{
    Graphics::Gdi::*,
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::*,
    },
};
use windows_core::w;

unsafe extern "C" {
    fn hal_xess_probe_interpolated_frames(xess: *mut c_void, enabled: u32) -> i32;
    fn hal_xess_probe_last_result(xess: *mut c_void) -> i32;
}
unsafe extern "system" {
    fn PrintWindow(window: HWND, dc: HDC, flags: u32) -> i32;
    fn DwmFlush() -> i32;
}

struct TestWindow(HWND);

impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn wait_until(mut complete: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !complete() {
        assert!(Instant::now() < deadline, "Timed out waiting for XeSS-FG");
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
}

// Read the composed client image after the last Present. The application's
// proxy back buffers contain originals, so reading those cannot test XeSS output.
fn read_output(window: HWND, width: usize, height: usize) -> Vec<u32> {
    thread::sleep(Duration::from_millis(150));
    assert_eq!(unsafe { DwmFlush() }, 0);
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width as i32;
        info.bmiHeader.biHeight = -(height as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut data = ptr::null_mut();
        let dib = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut data, None, 0).unwrap();
        let old = SelectObject(dc, HGDIOBJ(dib.0));
        let ok = PrintWindow(window, dc, 3); // PW_CLIENTONLY | PW_RENDERFULLCONTENT
        let _ = GdiFlush();
        let image = std::slice::from_raw_parts(data.cast::<u32>(), width * height).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(dc);
        assert_ne!(ok, 0, "Could not read the XeSS test window");
        image
    }
}

fn pixel_window() -> (TestWindow, VideoFormat) {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let format = VideoFormat {
        width: 960,
        height: 540,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    let (w, h) = (format.width as usize, format.height as usize);
    let window = TestWindow(unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Halcyon XeSS pixel test"),
            WS_POPUP,
            0,
            0,
            w as i32,
            h as i32,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    });
    unsafe {
        let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
    }
    (window, format)
}

#[test]
#[ignore = "Requires a composed Windows desktop and XeSS-FG"]
fn hud_xess_keeps_a_stationary_mark_on_generated_output() {
    for flags in [2, crate::settings::Hud::ALL.flags()] {
        check_hud_xess(flags);
    }
}

fn check_hud_xess(flags: u32) {
    let (window, format) = pixel_window();
    let (w, h) = (format.width as usize, format.height as usize);
    let gpu = Gpu::new(window.0).unwrap();
    gpu.set_format(format).unwrap();
    let runtime = crate::storage::runtime("intel");
    let mut xess = gpu.load_xess(&runtime, format.width, format.height, 2).unwrap();
    xess.set_motion(FlowSettings::default()).unwrap();
    wait_until(|| xess.attach().unwrap());
    assert!(status(unsafe { hal_xess_probe_interpolated_frames(xess.handle.as_ptr(), 1) }).unwrap());
    let pool = BufferPool::default();
    let mut previous = None;
    for id in 1..=12 {
        xess.begin_frame(id).unwrap();
        xess.prepare_frame(id).unwrap();
        let mut pixels = pool.buffer(format.byte_len());
        pixels.bytes.fill(128);
        for (i, v) in pixels.bytes[..w * h].iter_mut().enumerate() {
            let (x, y) = (i % w, i / w);
            *v = if x == w / 2 && y.abs_diff(h / 2) < 16 {
                235
            } else if (x / 8 + id as usize).is_multiple_of(2) {
                45
            } else {
                126
            };
        }
        let input = CaptureFrame {
            format,
            sequence: id.into(),
            pts: format.rate.time(id.into()),
            arrival: Instant::now(),
            file_release: None,
            copy_time: Duration::ZERO,
            pixels: Arc::new(pixels),
        };
        let current = gpu.upload(&input, false).unwrap().unwrap();
        if let Some(prior) = &previous {
            gpu.protect_hud(prior, &current, flags).unwrap();
        }
        wait_until(|| {
            xess.present(&current, id == 1, 0, DisplaySync::Vsync, 2, id).unwrap().is_some_and(|r| r.queued > 0)
        });
        previous = Some(current);
    }
    let output = read_output(window.0, w, h);
    assert_eq!(unsafe { hal_xess_probe_last_result(xess.handle.as_ptr()) }, 0);
    let row = &output[(h / 2) * w..(h / 2 + 1) * w];
    assert!(row[w / 2] as u8 > 220, "missing reticle: {:?}", row[w / 2].to_le_bytes());
    assert!((row[w / 2 - 6] as u8) < 190 && (row[w / 2 + 6] as u8) < 190);
}

#[test]
#[ignore = "Requires a composed Windows desktop, XeSS-FG and the three optical flow providers"]
fn xess_interpolated_pixels_respond_to_motion_vectors() {
    let (window, format) = pixel_window();
    let (w, h) = (format.width as usize, format.height as usize);
    let gpu = Gpu::new(window.0).unwrap();
    gpu.set_format(format).unwrap();
    let runtime = crate::storage::runtime("intel");
    let mut xess = gpu.load_xess(&runtime, format.width, format.height, 2).unwrap();
    xess.set_motion(FlowSettings::default()).unwrap();
    wait_until(|| xess.attach().unwrap());
    assert!(status(unsafe { hal_xess_probe_interpolated_frames(xess.handle.as_ptr(), 1) }).unwrap());

    let pool = BufferPool::default();
    let mut frame_id = 0;
    let mut zero = Vec::new();
    for provider in [None, Some(FlowProvider::Nvofa), Some(FlowProvider::FidelityFx), Some(FlowProvider::Dis), None] {
        let settings = FlowSettings {
            enabled: provider.is_some(),
            provider: provider.unwrap_or_default(),
            ..FlowSettings::default()
        };
        gpu.configure_flow(settings, settings.enabled, false).unwrap();
        xess.set_motion(settings).unwrap();
        let before = gpu.flow_usage().1;
        let mut previous = None;
        for step in 0..12 {
            frame_id += 1;
            xess.begin_frame(frame_id).unwrap();
            xess.prepare_frame(frame_id).unwrap();
            let mut pixels = pool.buffer(format.byte_len());
            simulation::draw(&mut pixels.bytes, format, 16 + 4 * step);
            let id = u64::from(frame_id);
            let input = CaptureFrame {
                format,
                sequence: id,
                pts: format.rate.time(id),
                arrival: Instant::now(),
                file_release: None,
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            };
            let current = gpu.upload(&input, false).unwrap().unwrap();
            let use_flow = settings.enabled && previous.is_some();
            if use_flow {
                wait_until(|| gpu.flow(previous.as_ref().unwrap(), &current, id - 1, id).unwrap());
            }
            wait_until(|| {
                xess.present(&current, step == 0, u32::from(use_flow), DisplaySync::Vsync, 2, frame_id)
                    .unwrap()
                    .is_some_and(|p| p.queued > 0)
            });
            previous = Some(current);
        }
        // Give the SDK presentation thread and DWM time to display the final pair.
        let image: Vec<_> = read_output(window.0, w, h).into_iter().map(|bgra| bgra as u8).collect();
        let name = provider.map_or(if zero.is_empty() { "zero" } else { "zero-repeat" }, FlowProvider::name);
        if let Some(dir) = std::env::var_os("HALCYON_XESS_SAMPLES") {
            std::fs::create_dir_all(&dir).unwrap();
            let mut pgm = format!("P5\n{w} {h}\n255\n").into_bytes();
            pgm.extend_from_slice(&image);
            std::fs::write(Path::new(&dir).join(format!("{name}.pgm")), pgm).unwrap();
        }
        let (background, target) = (image[8 * w + 8], image[250 * w + 320]);
        let fg_result = unsafe { hal_xess_probe_last_result(xess.handle.as_ptr()) };
        assert_eq!(fg_result, 0, "{name}: XeSS-FG interpolation failed");
        assert!(
            background < 64 && target > 90,
            "{name}: final moving target missing, background {background}, target {target}"
        );
        let after = gpu.flow_usage().1;
        assert_eq!(after.xess_inputs - before.xess_inputs, if settings.enabled { 11 } else { 0 });
        assert_eq!((after.overlay_draws, after.nr_inputs), (0, 0));
        if zero.is_empty() {
            zero = image;
            continue;
        }
        let changed = zero.iter().zip(&image).filter(|(a, b)| u8::abs_diff(**a, **b) >= 4).count();
        eprintln!("{name}: {changed} / {} interpolated pixels changed by at least four levels", w * h);
        if settings.enabled {
            assert!(changed > 100);
        } else {
            assert_eq!(changed, 0);
        }
    }

    // Compare the generated overlay with the source overlays of a moving pair.
    let settings = FlowSettings { enabled: true, provider: FlowProvider::FidelityFx, ..FlowSettings::default() };
    gpu.configure_flow(settings, true, true).unwrap();
    xess.set_motion(settings).unwrap();
    let mut present = |texture: &Texture, reset, motion, generate| {
        frame_id += 1;
        xess.begin_frame(frame_id).unwrap();
        xess.prepare_frame(frame_id).unwrap();
        let mut generated = 0;
        wait_until(|| {
            xess.present(texture, reset, motion, DisplaySync::Vsync, if generate { 2 } else { 1 }, frame_id)
                .unwrap()
                .is_some_and(|result| {
                    generated = result.generated;
                    result.queued > 0
                })
        });
        generated
    };
    let mut previous = None;
    let mut penultimate = None;
    for step in 0..12 {
        let id = 100 + step;
        let mut pixels = pool.buffer(format.byte_len());
        simulation::draw(&mut pixels.bytes, format, 16 + 4 * step);
        let input = CaptureFrame {
            format,
            sequence: id,
            pts: format.rate.time(id),
            arrival: Instant::now(),
            file_release: None,
            copy_time: Duration::ZERO,
            pixels: Arc::new(pixels),
        };
        let current = gpu.upload(&input, false).unwrap().unwrap();
        let flags =
            gpu.process_source(&current, id, previous.as_ref().map(|texture| (texture, id - 1)), false).unwrap();
        if step > 0 {
            assert_ne!(flags & 1, 0);
        }
        present(&current, step == 0, if step == 0 { 0 } else { 2 }, true);
        if step == 11 {
            penultimate = previous.take();
        }
        previous = Some(current);
    }
    let current = previous.unwrap();
    assert_eq!(unsafe { hal_xess_probe_last_result(xess.handle.as_ptr()) }, 0, "XeSS-FG overlay interpolation failed");
    let arrow_mask = || {
        read_output(window.0, w, h)
            .into_iter()
            .map(|bgra| {
                let [blue, green, red, _] = bgra.to_le_bytes();
                green > 160 && green.saturating_sub(red) > 95 && green.saturating_sub(blue) > 65
            })
            .collect::<Vec<_>>()
    };
    let interpolated = arrow_mask();
    assert!(status(unsafe { hal_xess_probe_interpolated_frames(xess.handle.as_ptr(), 0) }).unwrap());
    let mut differences = Vec::new();
    for source in [&penultimate.unwrap(), &current] {
        assert_eq!(present(source, false, 0, false), 0);
        let original = arrow_mask();
        let different = original.iter().zip(&interpolated).filter(|(a, b)| a != b).count();
        differences.push(different);
    }
    let arrows = interpolated.iter().filter(|p| **p).count();
    eprintln!("Overlay: {arrows} generated arrow pixels, differences from the two originals: {differences:?}");
    assert!(arrows > 100 && differences.into_iter().min().unwrap() <= arrows / 100);
    // The debug view presents only one output. Normal playback reports both.
    assert!((0..4).map(|_| present(&current, false, 2, true)).sum::<u32>() > 0);
    gpu.configure_flow(settings, true, false).unwrap();
    assert_eq!(present(&current, false, 0, false), 0);
    assert!(!arrow_mask().contains(&true), "Arrows remained after turning off the overlay");
}

#[test]
#[ignore = "Checks real XeFG swap-chain batches on a desktop GPU with multi-frame support"]
fn xess_multi_output_counts_and_session_restore() {
    let format = VideoFormat {
        width: 960,
        height: 540,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    let window = TestWindow(unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Halcyon XeSS multiplier test"),
            WS_POPUP,
            0,
            0,
            960,
            540,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    });
    unsafe {
        let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
    }
    let gpu = Gpu::new(window.0).unwrap();
    gpu.set_format(format).unwrap();
    let runtime = crate::storage::runtime("intel");
    let pool = BufferPool::default();
    for factors in [&[3, 4, 2, 4, 3][..], &[2], &[4]] {
        let mut xess = gpu.load_xess(&runtime, format.width, format.height, factors[0]).unwrap();
        xess.set_motion(FlowSettings::default()).unwrap();
        wait_until(|| xess.attach().unwrap());
        assert_eq!(xess.maximum, if factors[0] > 2 { 4 } else { 2 });
        let mut frame = 0;
        for &factor in factors {
            let mut batches = Vec::new();
            for step in 0..12 {
                frame += 1;
                let mut pixels = pool.buffer(format.byte_len());
                simulation::draw(&mut pixels.bytes, format, 10 + u64::from(frame));
                xess.begin_frame(frame).unwrap();
                xess.prepare_frame(frame).unwrap();
                let id = u64::from(frame);
                let texture = gpu
                    .upload(
                        &CaptureFrame {
                            format,
                            sequence: id,
                            pts: format.rate.time(id),
                            arrival: Instant::now(),
                            file_release: None,
                            copy_time: Duration::ZERO,
                            pixels: Arc::new(pixels),
                        },
                        false,
                    )
                    .unwrap()
                    .unwrap();
                wait_until(|| {
                    let Some(p) = xess
                        .present(&texture, step == 0, 0, DisplaySync::Vsync, factor, frame)
                        .unwrap()
                        .filter(|p| p.queued > 0)
                    else {
                        return false;
                    };
                    batches.push((p.queued, p.generated));
                    true
                });
            }
            eprintln!("XeSS {factor}x (queued, generated): {batches:?}");
            assert!(batches[3..].iter().all(|&counts| counts == (factor, factor - 1)));
        }
    }
}

#[test]
#[ignore = "Requires the Windows desktop, XeSS-FG multi-frame support and all three optical flow providers"]
fn xess_optical_flow_recovers_on_the_next_pair() {
    let format = VideoFormat {
        width: 960,
        height: 540,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    let window = TestWindow(unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Halcyon XeSS flow test"),
            WS_POPUP,
            0,
            0,
            960,
            540,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    });
    unsafe {
        let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
    }
    let gpu = Gpu::new(window.0).unwrap();
    gpu.set_format(format).unwrap();
    let runtime = crate::storage::runtime("intel");
    let mut xess = gpu.load_xess(&runtime, format.width, format.height, 4).unwrap();
    let pool = BufferPool::default();
    let mut frame = 0;
    for provider in [FlowProvider::Nvofa, FlowProvider::FidelityFx, FlowProvider::Dis] {
        eprintln!("Testing XeSS flow recovery with {provider:?}");
        let settings = FlowSettings { enabled: true, provider, ..Default::default() };
        gpu.configure_flow(settings, true, false).unwrap();
        xess.set_motion(settings).unwrap();
        wait_until(|| xess.attach().unwrap());
        for factor in [2, 3, 4] {
            let before = gpu.flow_usage().1;
            let mut previous = None;
            let mut samples = 0;
            for step in 0..12 {
                frame += 1;
                xess.begin_frame(frame).unwrap();
                xess.prepare_frame(frame).unwrap();
                let id = u64::from(frame);
                let mut pixels = pool.buffer(format.byte_len());
                simulation::draw(&mut pixels.bytes, format, 10 + id);
                let input = CaptureFrame {
                    format,
                    sequence: id,
                    pts: format.rate.time(id),
                    arrival: Instant::now(),
                    file_release: None,
                    copy_time: Duration::ZERO,
                    pixels: Arc::new(pixels),
                };
                let current = gpu.upload(&input, false).unwrap().unwrap();
                let reset = step == 0 || step == 6; // Miss one field without disabling the swap chain.
                if !reset {
                    wait_until(|| gpu.flow(previous.as_ref().unwrap(), &current, id - 1, id).unwrap());
                }
                wait_until(|| {
                    let Some(p) = xess
                        .present(&current, reset, u32::from(!reset), DisplaySync::Vsync, factor, frame)
                        .unwrap()
                        .filter(|p| p.queued > 0)
                    else {
                        return false;
                    };
                    if step >= 3 {
                        let expected = if reset { 1 } else { factor };
                        assert_eq!(
                            (p.queued, p.generated),
                            (expected, expected - 1),
                            "{provider:?} {factor}x step {step}"
                        );
                    }
                    true
                });
                samples += gpu.source_times().filter(|t| t[0] > 0. && t[1] < 0.).count();
                previous = Some(current);
            }
            let after = gpu.flow_usage().1;
            assert_eq!((after.searches - before.searches, after.xess_inputs - before.xess_inputs), (10, 10));
            assert!(samples > 0, "missing flow timestamps for {provider:?} at {factor}x");
        }
    }
}
