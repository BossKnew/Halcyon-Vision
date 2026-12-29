use super::*;
use surface::{Role, measure};
use windows::Win32::{Foundation::POINT, Graphics::Gdi::*};

const DARK_FIELD: u32 = 0x00423b36;
const DARK_DISABLED_FIELD: u32 = 0x00352f2b;

pub(super) fn register(instance: HINSTANCE) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| register_video_windows(instance).unwrap());
}

fn bounds(parent: HWND, child: HWND) -> RECT {
    unsafe {
        let mut r = RECT::default();
        GetWindowRect(child, &mut r).unwrap();
        let mut p = POINT { x: r.left, y: r.top };
        let _ = ScreenToClient(parent, &mut p);
        RECT { left: p.x, top: p.y, right: p.x + r.right - r.left, bottom: p.y + r.bottom - r.top }
    }
}

fn visible(w: HWND) -> bool {
    unsafe { GetWindowLongW(w, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 }
}

fn combo_list(menu: HWND) -> HWND {
    unsafe {
        let mut info = COMBOBOXINFO { cbSize: size_of::<COMBOBOXINFO>() as u32, ..Default::default() };
        GetComboBoxInfo(menu, &mut info).unwrap();
        info.hwndList
    }
}

fn strings(w: HWND, role: Role) -> Vec<String> {
    unsafe {
        if role == Role::Choice {
            return (0..SendMessageW(w, CB_GETCOUNT, None, None).0 as usize)
                .map(|idx| {
                    let mut buf = vec![0u16; SendMessageW(w, CB_GETLBTEXTLEN, Some(WPARAM(idx)), None).0 as usize + 1];
                    let n = SendMessageW(w, CB_GETLBTEXT, Some(WPARAM(idx)), Some(LPARAM(buf.as_mut_ptr() as isize))).0
                        as usize;
                    String::from_utf16_lossy(&buf[..n])
                })
                .collect();
        }
        let mut buf = vec![0u16; GetWindowTextLengthW(w) as usize + 1];
        let n = GetWindowTextW(w, &mut buf) as usize;
        vec![String::from_utf16_lossy(&buf[..n])]
    }
}

fn audit(app: &App, width: i32, height: i32, dpi: i32, issues: &mut std::collections::BTreeSet<String>) {
    let lang = app.config.language.locale();
    let px = |n: i32| (n * dpi + 48) / 96;
    let [brand, settings, language] = [BRAND, SETTINGS, LANGUAGE].map(|id| bounds(app.window, app.controls[id]));
    assert_eq!(brand.right - brand.left, px(42) + measure(app.controls[BRAND], "Halcyon-Vision") + px(2));
    assert_eq!(language.left - settings.right, px(8));
    assert_eq!(width - language.right, px(16));
    if visible(app.controls[SOURCE]) {
        let source = bounds(app.window, app.controls[SOURCE]);
        assert_eq!(source.left - brand.right, px(8));
        assert_eq!(source.right - source.left, language.right - language.left);
        assert!(source.right < settings.left);
    }
    assert_eq!(visible(app.controls[METERS]), app.meters_open);
    assert!(visible(app.controls[PERFORMANCE]));
    if app.meters_open {
        let meters = bounds(app.window, app.controls[METERS]);
        assert!(meters.right - meters.left <= (layout::MAX_METER_WIDTH * dpi + 48) / 96);
    }
    if visible(app.controls[LEVEL]) {
        let caption = bounds(app.window, app.controls[CAPTION + LEVEL]);
        let tiers = [0, 1, 2, 3].map(|i| bounds(app.window, app.controls[LEVEL + i]));
        assert!(caption.bottom <= tiers[0].top);
        assert_eq!((tiers[0].left, tiers[3].right), (caption.left, caption.right));
        for pair in tiers.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert_eq!((a.top, a.bottom), (b.top, b.bottom));
            assert!(a.right < b.left && ((a.right - a.left) - (b.right - b.left)).abs() <= 1);
        }
    }
    let mut seen: Vec<(usize, RECT)> = Vec::new();
    for (id, window, role) in app.controls.items().filter(|(_, w, _)| visible(*w)) {
        let r = bounds(app.window, window);
        if role == Role::Choice {
            let &(_, x, y, w, h) = app.placements.iter().find(|p| p.0 == id).unwrap();
            if (r.left, r.top, r.right - r.left, r.bottom - r.top) != (x, y, w, h) {
                issues.insert(format!("{lang} {dpi} dpi / {id}: native combo {r:?} differs from {x},{y} {w}×{h}"));
            }
        }
        if r.left < 0 || r.top < 0 || r.bottom > height || r.right > width || r.left >= r.right || r.top >= r.bottom {
            issues.insert(format!("{lang} {dpi} dpi / {width}×{height} control {id}: {r:?}"));
        }
        for (other, prev) in &seen {
            if r.left < prev.right && r.top < prev.bottom && prev.left < r.right && prev.top < r.bottom {
                issues.insert(format!("{lang} {dpi} dpi: overlap {id} / {other}"));
            }
        }
        seen.push((id, r));
        if id == SOURCE_NOTE {
            continue;
        } // wraps to the available panel height
        let inset = match role {
            Role::Brand => 42,
            Role::Heading => 30,
            Role::Primary | Role::Action | Role::Transport => 31,
            Role::TransportIcon | Role::ToolbarIcon => {
                assert_eq!(r.right - r.left, r.bottom - r.top);
                continue;
            }
            Role::Stats | Role::Dashboard | Role::RateWarning => continue,
            Role::Toggle | Role::AccentToggle => 64,
            Role::Radio => 44,
            Role::Choice if matches!(id, LANGUAGE | SOURCE) => 65,
            Role::Choice if id == SPEED => 8,
            Role::Choice => 41,
            Role::Status => 20,
            Role::Weights => 16,
            Role::Number => 5,
            Role::Timeline | Role::Slider | Role::Rule => continue,
            _ => 4,
        };
        let available = r.right - r.left - (inset * dpi + 48) / 96;
        for (index, text) in strings(window, role).into_iter().enumerate() {
            let size = measure(window, &text);
            if id == LANGUAGE && Some(index) != selection(window) {
                let list_width = unsafe { SendMessageW(window, CB_GETDROPPEDWIDTH, None, None).0 as i32 };
                assert!(list_width >= size + 20 * dpi / 96, "{lang}: clipped language option {text}");
                continue;
            }
            if size > available {
                issues.insert(format!("{lang} {dpi} dpi / {id}: {text} needs {size}, has {available}"));
            }
        }
    }
}

// Optional pixel snapshots of the same controls tested above. No desktop capture,
// real devices, user settings or active window are needed.
pub(super) fn render(app: &App, width: i32, height: i32, name: &str) {
    let save = std::env::var_os("HALCYON_UI_SNAPSHOTS").is_some();
    let check_timeline = matches!(name, "zh-Hans-Light-4-1280" | "zh-Hans-Dark-4-1280" | "zh-Hans-Light-fullscreen");
    let check_idle = matches!(name, "zh-Hans-Light-0-1280" | "zh-Hans-Light-fullscreen-idle");
    let check_off = name == "zh-Hans-Dark-10-1280";
    let check_choices = app.page == 1 && app.fullscreen.is_none();
    let check_popup = name.ends_with("-open");
    let check_accent = name.starts_with("hud-theme-");
    if !save && !check_timeline && !check_idle && !check_off && !check_choices && !check_popup && !check_accent {
        return;
    }
    let (field, disabled_field) = if app.config.appearance == Appearance::Light {
        (0x00eee9e4, 0x00e0dbd6)
    } else {
        (DARK_FIELD, DARK_DISABLED_FIELD)
    };
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut data = ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut data, None, 0).unwrap();
        let original = SelectObject(dc, HGDIOBJ(bitmap.0));
        let draw = |handle| {
            SendMessageW(handle, WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), Some(LPARAM(PRF_CLIENT as isize)));
        };
        draw(app.window);
        // Mirror the layered children above the opaque preview in offline snapshots.
        let mut controls: Vec<_> = app.controls.items().filter(|(_, w, _)| visible(*w)).collect();
        controls
            .sort_by_key(|(_, _, role)| matches!(role, Role::FpsOverlay | Role::FullscreenHint | Role::RateWarning));
        for (_, handle, role) in controls {
            let r = bounds(app.window, handle);
            let saved = SaveDC(dc);
            let _ = SetViewportOrgEx(dc, r.left, r.top, None);
            let _ = IntersectClipRect(dc, 0, 0, r.right - r.left, r.bottom - r.top);
            if role == Role::Number {
                // Include the rounded non-client margins of the centered native edit.
                SendMessageW(
                    handle,
                    WM_PRINT,
                    Some(WPARAM(dc.0 as usize)),
                    Some(LPARAM((PRF_NONCLIENT | PRF_CLIENT) as isize)),
                );
            } else {
                draw(handle);
            }
            let _ = RestoreDC(dc, saved);
        }
        if check_popup {
            // Print the native list off-screen, without opening a desktop popup.
            let menu = app.controls[UPSCALER];
            let list = combo_list(menu);
            let r = bounds(app.window, menu);
            let row = SendMessageW(list, LB_GETITEMHEIGHT, None, None).0 as i32;
            let h = row * SendMessageW(list, LB_GETCOUNT, None, None).0 as i32;
            let w = r.right - r.left;
            SetWindowPos(list, None, 0, 0, w + 2, h + 2, SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE).unwrap();
            let saved = SaveDC(dc);
            let _ = SetViewportOrgEx(dc, r.left, r.bottom + 2, None);
            let _ = IntersectClipRect(dc, 0, 0, w, h);
            draw(list);
            let _ = RestoreDC(dc, saved);
            let y = r.bottom + 2 + row * Upscaler::Vsr as i32 + row / 2;
            assert_eq!(GetPixel(dc, r.left + 4, y).0, disabled_field, "unavailable VSR row in {name}");
        }
        let _ = GdiFlush();
        if check_accent {
            let accent = match app.config.theme {
                Theme::Default => [0x00636b05, 0x00cdde67],
                Theme::ViceCity => [0x00702090, 0x00cf90ff],
                Theme::Cyberpunk => [0x00725b00, 0x000aeefc],
                Theme::Zelda => [0x004a600c, 0x0079daf9],
            }[usize::from(app.config.appearance == Appearance::Dark)];
            let r = bounds(app.window, app.controls[HUD_ALL]);
            let y = (r.top + r.bottom) / 2;
            assert_eq!(GetPixel(dc, r.right - 36, y).0, accent, "master switch in {name}");
            let label = (r.top + 4..r.bottom - 4)
                .flat_map(|row| (r.left + 9..r.left + 80).map(move |x| (x, row)))
                .any(|(x, row)| GetPixel(dc, x, row).0 == accent);
            assert!(label, "master label in {name}");
        }
        if check_choices {
            let xess = app.config.backend == Backend::Xess;
            assert_eq!(selection(app.controls[MOTION]), Some(usize::from(xess && app.config.flow.enabled)));
            for id in [BACKEND, MULTIPLIER, QUALITY, MOTION] {
                let editable = matches!(id, BACKEND | MULTIPLIER) || (id == QUALITY && !xess) || (id == MOTION && xess);
                let control = app.controls[id];
                assert!(visible(control) && visible(app.controls[CAPTION + id]), "field {id} in {name}");
                assert_eq!(enabled(control), editable, "control {id} in {name}");
                assert_eq!(enabled(app.controls[CAPTION + id]), editable, "caption {id} in {name}");
                let r = bounds(app.window, control);
                let fill = GetPixel(dc, r.left + 4, (r.top + r.bottom) / 2).0;
                assert_eq!(fill, if editable { field } else { disabled_field }, "control {id} in {name}");
            }
        }
        if check_off {
            // Check the painted caption, not just the underlying combo index.
            let menu = app.controls[UPSCALER];
            assert_eq!(selection(menu), Some(0));
            let r = bounds(app.window, menu);
            let text_pixels = (r.top + 4..r.bottom - 4)
                .flat_map(|y| (r.left + 9..r.left + 40).map(move |x| (x, y)))
                .filter(|&(x, y)| GetPixel(dc, x, y).0 & 0xff > 160)
                .count();
            assert!(text_pixels > 15, "Off label was blank");
        }
        if check_idle {
            assert!(visible(app.controls[EMPTY]) && !visible(app.controls.video_area));
            let empty = bounds(app.window, app.controls[EMPTY]);
            assert_eq!(GetPixel(dc, 1, empty.top + 1).0, 0x00f7f4f1, "idle prompt background");
        }
        if check_timeline {
            assert!(visible(app.controls.video_area) && !visible(app.controls[EMPTY]));
            let light = app.config.appearance == Appearance::Light;
            let surface = if light { 0x00ffffff } else { 0x00181310 };
            let viewport = bounds(app.window, app.controls.video_area);
            // Sample both parent margins and child backgrounds. A mismatched
            // parent would leave strips of the previous color between controls.
            assert_eq!(GetPixel(dc, 1, viewport.top).0, 0x00181310);
            assert_eq!(GetPixel(dc, 1, viewport.bottom - 1).0, 0x00181310);
            assert_eq!(GetPixel(dc, 1, viewport.bottom).0, surface);
            assert_eq!(GetPixel(dc, 1, height - 1).0, surface);
            if viewport.top > 0 {
                assert_eq!(GetPixel(dc, 1, viewport.top - 1).0, surface);
            }
            for id in
                [STATUS, OUTPUT_RATES, TIME, TIMELINE, PLAY_PAUSE, VIDEO_STOP, SPEED, METERS, PERFORMANCE, FULLSCREEN]
            {
                if visible(app.controls[id]) {
                    let rect = bounds(app.window, app.controls[id]);
                    assert_eq!(GetPixel(dc, rect.left, rect.bottom - 1).0, surface, "control {id} in {name}");
                }
            }
            for id in [PLAY_PAUSE, VIDEO_STOP, SPEED, FULLSCREEN] {
                if visible(app.controls[id]) {
                    let r = bounds(app.window, app.controls[id]);
                    assert_eq!(GetPixel(dc, r.left + 4, (r.top + r.bottom) / 2).0, field, "button {id} in {name}");
                }
            }
            // At 00:34 of 02:12, both the painted thumb and the elapsed track
            // must be at the position reported by the clock, even without a drag.
            let bar = app.controls[TIMELINE];
            assert!(visible(bar) && enabled(bar));
            let r = bounds(app.window, bar);
            let x = r.left + 8 + (r.right - r.left - 16) * 34 / 132;
            let y = (r.top + r.bottom) / 2;
            let active = if light { 0x00737c06 } else { 0x00c6e068 };
            let remaining = if light { 0x00e4ddd6 } else { 0x004f443d };
            assert_eq!(GetPixel(dc, r.left + 20, y).0, active);
            assert_eq!(GetPixel(dc, x, y - 3).0, active);
            assert_eq!(GetPixel(dc, x + 14, y).0, remaining);
        }
        if save {
            std::fs::create_dir_all("target/ui-audit").unwrap();
            let pixels = std::slice::from_raw_parts(data.cast::<u8>(), (width * height * 4) as usize);
            let mut bmp = b"BM".to_vec();
            for value in [54 + pixels.len() as i32, 0, 54, 40, width, -height, 0x200001, 0, 0, 0, 0, 0, 0] {
                bmp.extend(value.to_le_bytes());
            }
            bmp.extend(pixels);
            std::fs::write(format!("target/ui-audit/{name}.bmp"), bmp).unwrap();
        }
        SelectObject(dc, original);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
    }
}

// UI fixtures supply capabilities independently of the machine running Cargo.
pub(super) fn supported_device(app: &mut App) {
    assert!(app.launch.mock_device && app.rtx_probe.is_none());
    app.features = crate::gpu::Features { vfg: true, xess: true, reflex: true, memc: true };
    app.rtx_hdr_available = true;
    app.nr_editions = NrEdition::Compatible as u32;
}

pub(super) fn with_offscreen_app(class_name: PCWSTR, test: impl FnOnce(HWND, &RefCell<Option<App>>)) {
    use windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext;

    unsafe {
        let instance = GetModuleHandleW(None).unwrap().into();
        register(instance);
        let previous_dpi = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let state = WindowState::default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class_name,
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&class), 0);
        // Keep the test window off-screen, but visible to USER32 for layout and input.
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.lpszClassName,
            w!(""),
            WS_POPUP | WS_CLIPCHILDREN,
            -16000,
            -16000,
            3840,
            2054,
            None,
            None,
            Some(instance),
            Some(ptr::from_ref(&state).cast()),
        )
        .unwrap();
        // The pixel assertions in this fixture use the original teal palette.
        let settings = Settings {
            language: Language::Hans,
            appearance: Appearance::Dark,
            theme: Theme::Default,
            ..Settings::simulation()
        };
        let launch = Launch {
            mock_device: true,
            simulation: Some(Simulation::default()),
            settings: Some(settings),
            ..Launch::default()
        };
        let mut app = App::new(window, launch, Instant::now()).unwrap();
        supported_device(&mut app);
        app.hdr_available = true;
        app.vsr_available = false;
        app.labels();
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        let _ = RedrawWindow(Some(window), None, None, RDW_UPDATENOW | RDW_ALLCHILDREN | RDW_INVALIDATE);
        *state.app.borrow_mut() = Some(app);
        // USER32 keeps a pointer to the stack-owned state until DestroyWindow.
        // Clean up before unwinding so a subsequent test can reuse this thread.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(window, &state.app)));
        DestroyWindow(window).unwrap();
        UnregisterClassW(class.lpszClassName, Some(instance)).unwrap();
        let _ = SetThreadDpiAwarenessContext(previous_dpi);
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}

#[test]
fn capture_mode_refresh_removes_stale_rates_and_recovers_a_pinned_selection() {
    with_offscreen_app(w!("HalcyonCaptureSwitch"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.change(TAB, 0);
        let panel = app.capture_panel.as_mut().unwrap();
        let mut saved = CaptureSettings::default();
        saved.mode.rate = Some(Rate::FPS_120);
        let mut caps = capture::Capabilities::default();
        let m = crate::capture_settings::CaptureMode {
            width: 1920,
            height: 1080,
            pixel: PixelFormat::Nv12,
            rate: Rate::FPS_60,
        };
        for high in [false, true, false, true] {
            caps.modes = vec![m];
            if high {
                caps.modes.push(crate::capture_settings::CaptureMode { rate: Rate::FPS_120, ..m })
            }
            panel.refresh(window, &caps, &saved);
            assert_eq!(
                unsafe { SendMessageW(app.controls[RATE], CB_GETCOUNT, None, None).0 },
                if high { 3 } else { 2 }
            );
            assert_eq!(panel.read(window).mode.rate, high.then_some(Rate::FPS_120));
            assert_eq!(panel.committed(window, &saved).mode.rate, saved.mode.rate);
        }
    });
}

#[test]
fn capture_selectors_allow_all_eight_auto_combinations() {
    with_offscreen_app(w!("HalcyonCaptureChoices"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.change(TAB, 0);
        for mask in 0..8 {
            for (id, bit, choice) in [(RESOLUTION, 1, 1), (RATE, 2, 3), (FORMAT, 4, 1)] {
                let index = if mask & bit == 0 { 0 } else { choice };
                assert!(enabled(app.controls[id]));
                unsafe { SendMessageW(app.controls[id], CB_SETCURSEL, Some(WPARAM(index)), None) };
                app.change(id, CBN_SELCHANGE as usize);
            }
            let panel = app.capture_panel.as_mut().unwrap();
            let settings = panel.read(window);
            assert_eq!(settings.mode.resolution, (mask & 1 != 0).then_some((3840, 2160)));
            assert_eq!(settings.mode.rate, (mask & 2 != 0).then_some(Rate::FPS_60));
            assert_eq!(settings.mode.pixel, (mask & 4 != 0).then_some(PixelFormat::Nv12));
            panel.translate(window, Language::Hans);
            assert_eq!(panel.read(window), settings);
        }
        // Releasing just the resolution must retain both other selections.
        unsafe { SendMessageW(app.controls[RESOLUTION], CB_SETCURSEL, Some(WPARAM(0)), None) };
        app.change(RESOLUTION, CBN_SELCHANGE as usize);
        let mode = app.capture_panel.as_ref().unwrap().read(window).mode;
        assert_eq!(mode.resolution, None);
        assert_eq!((mode.rate, mode.pixel), (Some(Rate::FPS_60), Some(PixelFormat::Nv12)));
    });
}

#[test]
#[ignore = "Requires D3D12 and a Windows audio output. Can use a named capture card or an audio endpoint with simulated video."]
fn capture_monitor_recovers_after_display_wake() {
    use windows::Win32::System::SystemServices::GUID_SESSION_DISPLAY_STATUS;

    with_offscreen_app(w!("HalcyonCaptureWakeTest"), |window, state| {
        {
            let mut state = state.borrow_mut();
            let app = state.as_mut().unwrap();
            app.config.generation_enabled = false;
            if let Ok(name) = std::env::var("HALCYON_CAPTURE_PROBE") {
                app.launch.simulation = None;
                app.media = Some(MediaFoundation::start().unwrap());
                app.inputs = capture::inputs().unwrap();
                let index =
                    app.inputs.iter().position(|input| input.name == name).expect("Named capture device not found");
                let id = &app.inputs[index].id;
                let mut settings = CapturePreferences::load().unwrap().get(id);
                settings.audio = AudioChoice::Auto;
                app.capture_preferences.set(id.clone(), settings);
                app.labels();
                unsafe {
                    SendMessageW(app.controls[INPUT], CB_SETCURSEL, Some(WPARAM(index)), None);
                }
            } else {
                app.launch.simulation = Some(Simulation {
                    width: 640,
                    height: 360,
                    audio: Some(SimulationAudio::Silence),
                    ..Simulation::default()
                });
                app.capture_preferences.set(
                    SIMULATED_DEVICE.into(),
                    CaptureSettings { audio: AudioChoice::Embedded, ..Default::default() },
                );
            }
            app.start();
            if app.launch.simulation.is_some()
                && let Ok(name) = std::env::var("HALCYON_WAKE_TEST_ENDPOINT")
            {
                app.media = Some(MediaFoundation::start().unwrap());
                let endpoint = audio::endpoints()
                    .unwrap()
                    .into_iter()
                    .find(|input| input.name == name)
                    .expect("Named recording endpoint not found");
                let sync = app.audio_sync.clone().unwrap();
                app.audio = None;
                app.start_capture_audio(Some(audio::Source::Endpoint(endpoint.id)), &sync);
            }
        }
        let wait_audio = |played: u64, reopens: u64| {
            let start = Instant::now();
            loop {
                unsafe {
                    SendMessageW(window, WM_TIMER, Some(WPARAM(1)), None);
                }
                {
                    let state = state.borrow();
                    let app = state.as_ref().unwrap();
                    let report = app
                        .audio_sync
                        .as_ref()
                        .unwrap_or_else(|| panic!("Capture did not start: {}", app.last.detail))
                        .report
                        .lock()
                        .unwrap()
                        .clone();
                    if report.played_frames >= played && report.stream_reopens >= reopens && report.error.is_empty() {
                        return report;
                    }
                    assert!(
                        start.elapsed() < Duration::from_secs(10),
                        "Capture {} / audio {} / input {} / played {} / reopens {}",
                        app.last.detail,
                        report.error,
                        report.input_frames,
                        report.played_frames,
                        report.stream_reopens
                    );
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let display = |value: u32| {
            #[repr(C)]
            struct DisplaySetting {
                guid: windows_core::GUID,
                bytes: u32,
                value: u32,
            }
            let setting = DisplaySetting { guid: GUID_SESSION_DISPLAY_STATUS, bytes: 4, value };
            unsafe {
                SendMessageW(
                    window,
                    WM_POWERBROADCAST,
                    Some(WPARAM(PBT_POWERSETTINGCHANGE as usize)),
                    Some(LPARAM((&raw const setting) as isize)),
                );
            }
        };

        let first = wait_audio(4800, 0);
        display(1);
        display(2);
        display(1);
        let before = wait_audio(first.played_frames + 9600, first.stream_reopens);
        assert_eq!(before.stream_reopens, first.stream_reopens);
        {
            // Windows can deliver power broadcasts during a modal UI operation.
            let _modal = state.borrow_mut();
            display(0);
            display(1);
        }
        let wake = wait_audio(before.played_frames + 9600, before.stream_reopens + 1);
        assert!(wake.input_frames > before.input_frames);
        unsafe {
            SendMessageW(window, WM_POWERBROADCAST, Some(WPARAM(PBT_APMRESUMEAUTOMATIC as usize)), None);
        }
        let resumed = wait_audio(wake.played_frames + 9600, wake.stream_reopens + 1);
        assert!(resumed.input_frames > wake.input_frames);
        eprintln!(
            "Played frames before wake {}, after display wake {}, after system resume {}. Stream reopens {}.",
            before.played_frames, wake.played_frames, resumed.played_frames, resumed.stream_reopens
        );
        state.borrow_mut().as_mut().unwrap().stop();
    });
}

#[test]
fn sync_fallback_is_silent_and_only_sustained_frame_loss_draws_a_warning() {
    with_offscreen_app(w!("HalcyonFallbackTest"), |_, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.config.display_sync = DisplaySync::Vrr;
        app.labels();
        let checked = |w| SendMessageW(w, BM_GETCHECK, None, None).0 == 1;
        assert!(checked(app.controls[VRR]));
        let start = Instant::now();
        app.last.sampled_at = Some(start);
        app.last.presented = 1;
        app.vfg_notice.update(start, true, app.config, &app.last);
        assert!(!app.vfg_notice.limited()); // Worker has not applied the preference.
        app.last.applied_settings = Some(app.config);
        app.last.tearing_supported = true;
        app.last.display_sync = Some(DisplaySync::Vrr);
        app.vfg_notice.update(start, true, app.config, &app.last);
        assert!(!app.vfg_notice.limited());
        app.last.tearing_supported = false;
        app.last.display_sync = Some(DisplaySync::Vsync);
        app.labels();
        assert!(!checked(app.controls[VSYNC]) && checked(app.controls[VRR]));
        let unavailable = start + Duration::from_millis(250);
        for step in 0..=10 {
            let at = unavailable + Duration::from_millis(500 * step);
            app.last.sampled_at = Some(at);
            app.last.presented += 15;
            app.vfg_notice.update(at, true, app.config, &app.last);
            assert!(!app.vfg_notice.limited());
            assert_eq!(app.config.display_sync, DisplaySync::Vrr);
            assert_eq!(app.last.display_sync, Some(DisplaySync::Vsync));
            assert!(!app.vfg_notice.visible());
            assert_eq!(app.vfg_notice.history.entries().next().is_some(), step == 10);
        }
        app.change(VSYNC, 0);
        app.vfg_notice.update(unavailable + Duration::from_millis(5250), true, app.config, &app.last);
        assert!(!app.vfg_notice.limited());
        app.config.generation_enabled = true;
        app.config.backend = Backend::Vfg;
        app.config.multiplier = 2;
        app.last.applied_settings = Some(app.config);
        app.last.active_backend = Some(Backend::Vfg);
        app.last.requested_multiplier = 2;
        app.last.target_fps = 60.0;
        app.last.live_output = (Some(30.0), None, true);
        app.last.fallbacks.hit(crate::fallbacks::Reason::Late);
        let start = unavailable + Duration::from_secs(6);
        for step in 0..=28 {
            let at = start + Duration::from_millis(250 * step);
            app.last.sampled_at = Some(at);
            app.last.interpolation_pairs += 8;
            app.last.presented += 8;
            assert_eq!(app.vfg_notice.update(at, true, app.config, &app.last), step == 28);
        }
        let now = start + Duration::from_secs(7);
        let window = app.window;
        let hint = app.controls[PERFORMANCE_HINT];
        for full in [false, true] {
            if full {
                app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
            }
            app.layout();
            assert!(visible(hint));
            let escape = app.controls[FULLSCREEN_HINT];
            assert_eq!(visible(escape), full);
            if full {
                assert!(bounds(window, hint).bottom < bounds(window, escape).top);
                assert_backing(escape, 12, 12, 191);
                if std::env::var_os("HALCYON_UI_SNAPSHOTS").is_some() {
                    app.arrange(1280, 760, 96);
                    render(app, 1280, 760, "stacked-notices");
                }
            }
            assert_eq!(strings(hint, Role::FullscreenHint)[0], "⚠️性能受限，无法达到补帧目标");
            assert_backing(hint, 12, 12, 191);
            let red = control_pixels(hint, 12..13, 12..13)[0];
            assert!((136..=139).contains(&(red & 255)) && (red >> 8 & 255) < 24, "{red:x}");
            if !full && std::env::var_os("HALCYON_UI_SNAPSHOTS").is_some() {
                app.controls.theme(app.config, 96);
                app.labels();
                app.arrange(1280, 760, 96);
                render(app, 1280, 760, "performance-warning");
            }
        }
        assert!(app.vfg_notice.update(now + Duration::from_secs(5), true, app.config, &app.last));
        app.layout();
        assert!(visible(hint));
        let fade = app.overlays.fade_start(PERFORMANCE_HINT);
        app.animate_overlays(fade + Duration::from_millis(250));
        let escape = app.controls[FULLSCREEN_HINT];
        assert!(bounds(window, hint).bottom < bounds(window, escape).top);
        assert_backing(escape, 12, 12, 191);
        assert_backing(hint, 12, 12, 95);
        assert_eq!(strings(hint, Role::FullscreenHint)[0], "⚠️性能受限，无法达到补帧目标");
        app.animate_overlays(fade + Duration::from_millis(500));
        assert!(!visible(hint));
        assert!(visible(escape));
        app.fullscreen = None;
    });
}

#[test]
fn hud_and_fps_follow_committed_choices() {
    with_offscreen_app(w!("HalcyonHudOptionsTest"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        supported_device(app);
        app.config.language = Language::Hans;
        app.config.backend = Backend::Vfg;
        app.labels();
        app.change(TAB + 1, 0);
        let pos = app.controls[FPS_POSITION];
        app.controls.theme(app.config, 96);
        app.arrange(1280, 720, 96);
        render(app, 1280, 720, "hud-frames");
        assert_eq!(strings(app.controls[BACKEND], Role::Choice)[0], "NVIDIA VFG（RTX 30+）");
        assert_eq!(strings(app.controls[NR], Role::Choice)[1], "兼容版（RTX 20+）");
        let fps = app.controls[FPS_OVERLAY];
        assert_eq!(strings(app.controls[CAPTION + FPS_POSITION], Role::Caption), ["帧率显示"]);
        assert_eq!(strings(pos, Role::Choice), ["关闭", "左上", "右上", "左下", "右下"]);
        assert_eq!(strings(app.controls[MOTION], Role::Choice), ["自动"]);
        assert_eq!(strings(app.controls[DEDUP], Role::Choice), ["关闭", "60→30", "120→40", "自动去重"]);
        assert_eq!(strings(app.controls[FPS_SIZE], Role::Choice), ["大", "中", "小"]);
        assert!(!enabled(app.controls[FPS_SIZE]));
        let top = |id| bounds(window, app.controls[id]).top;
        assert!(top(TAB + 1) < top(HUD_TAB) && top(HUD_TAB) < top(TAB + FLOW_PAGE));
        app.change(TAB + NR_PAGE, 0);
        app.arrange(1280, 720, 96);
        render(app, 1280, 720, "hud-nr");
        app.change(HUD_TAB, 0);
        let checked = |app: &App, id| unsafe { SendMessageW(app.controls[id], BM_GETCHECK, None, None).0 == 1 };
        assert_eq!(strings(app.controls[HUD_ALL], Role::AccentToggle), ["一键启用"]);
        assert!(visible(app.controls[HUD_ALL]) && !checked(app, HUD_ALL));
        let generation = app.config.generation_enabled;
        app.change(HUD_ALL, 0);
        for id in HUD_OPTIONS {
            assert!(visible(app.controls[id]) && checked(app, id));
            assert!(checked(app, HUD_ALL));
            assert_eq!(app.worker_settings().hud, Hud::ALL);
            app.change(id, 0);
            assert!(!checked(app, HUD_ALL));
            assert_eq!(app.worker_settings().hud.flags().count_ones(), 4);
            for other in HUD_OPTIONS {
                assert_eq!(checked(app, other), other != id);
            }
            app.change(id, 0);
        }
        assert!(checked(app, HUD_ALL));
        app.change(HUD_ALL, 0);
        assert_eq!(app.worker_settings().hud, Hud::default());
        assert!(HUD_OPTIONS.into_iter().all(|id| !checked(app, id)));
        app.change(HUD_DYNAMIC, 0);
        app.change(HUD_ALL, 0);
        assert_eq!(app.worker_settings().hud, Hud::ALL);
        assert_eq!(app.config.generation_enabled, generation);
        app.arrange(1280, 720, 96);
        render(app, 1280, 720, "hud-options");
        let original = (app.config.appearance, app.config.theme);
        for appearance in [Appearance::Light, Appearance::Dark] {
            for theme in Theme::ALL {
                app.config.appearance = appearance;
                app.config.theme = theme;
                app.controls.theme(app.config, 96);
                render(app, 1280, 720, &format!("hud-theme-{theme:?}-{appearance:?}"));
            }
        }
        (app.config.appearance, app.config.theme) = original;
        app.controls.theme(app.config, 96);
        app.change(TAB + 1, 0);
        app.last.live_output = (Some(239.98), Some(210.38), false);
        app.update_output(Instant::now(), true);
        for (index, position) in FpsPosition::ALL.into_iter().enumerate() {
            unsafe {
                SendMessageW(pos, CB_SETCURSEL, Some(WPARAM(index)), None);
            }
            app.change(FPS_POSITION, CBN_SELCHANGE as usize);
            assert_eq!(app.config.fps_position, position);
            assert_eq!(visible(fps), index != 0);
            app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
            let mut previous = i32::MAX;
            for size in FpsSize::ALL {
                app.config.fps_size = size;
                app.arrange(1280, 720, 96);
                assert_eq!(visible(fps), index != 0);
                if index != 0 {
                    let rect = bounds(window, fps);
                    assert_eq!(rect.left > 640, matches!(index, 2 | 4));
                    assert_eq!(rect.top > 360, index >= 3);
                    assert!(rect.bottom - rect.top < previous);
                    previous = rect.bottom - rect.top;
                    assert_eq!(strings(fps, Role::FpsOverlay), ["240.0FPS/210.4FPS"]);
                    if index == 2 && size == FpsSize::Medium {
                        let pixels = control_pixels(fps, 0..rect.right - rect.left, 0..rect.bottom - rect.top);
                        assert!(pixels.iter().any(|v| (v >> 8) & 255 > 220 && v & 255 < 100 && (v >> 16) & 255 < 100));
                        render(app, 1280, 720, "hud-fullscreen");
                    }
                }
            }
            app.fullscreen = None;
            app.arrange(1280, 720, 96);
            assert_eq!(visible(fps), index != 0);
        }
        app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
        app.arrange(1280, 720, 96);
        app.update_output(Instant::now(), false);
        assert!(!visible(fps));
    });
}

#[test]
fn windowed_fps_follows_the_fitted_picture_and_playback() {
    with_offscreen_app(w!("HalcyonWindowedFpsTest"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        let fps = app.controls[FPS_OVERLAY];
        app.file = Some(file_playback::Playback::paused_fixture(Duration::from_secs(34), Duration::from_secs(132)));
        app.config.generation_enabled = false;
        app.config.fps_position = FpsPosition::TopLeft;
        app.page = 1;
        assert_eq!(app.source_rate(Rate::FPS_5994), "59.9 FPS");
        app.previous_status = "1920 × 1080   ·   NV12   ·   59.9 FPS   ·   SDR".into();
        label(app.controls[STATUS], &app.previous_status);
        app.update_transport(&app.file.as_ref().unwrap().status(), None);
        app.labels();
        app.arrange(1280, 760, 96);
        assert!(!visible(fps));
        let now = Instant::now();
        app.last.live_output = (Some(60.), None, true);
        app.update_output(now, true);
        assert!(visible(fps));
        assert_eq!(strings(fps, Role::FpsOverlay), ["60.0FPS/—"]);
        assert_eq!(app.output_rates, "60.0 FPS   ·   1% Low —");
        app.last.live_submit_low = Some(56.39);
        app.update_output(now, true);
        assert_eq!(strings(fps, Role::FpsOverlay), ["60.0FPS/56.4FPS"]);
        assert_eq!(app.output_rates, "60.0 FPS   ·   1% Low 56.4");
        for (width, height, dpi, sw, sh) in [
            (1280, 760, 96, 1920, 1080),
            (880, 500, 96, 3840, 1646),
            (1920, 1080, 144, 1080, 1920),
            (2560, 1440, 192, 1440, 1080),
        ] {
            app.last.source = Some(crate::video::VideoFormat {
                width: sw,
                height: sh,
                rate: Rate::FPS_5994,
                pixel: PixelFormat::Nv12,
                full_range: false,
                transfer: Transfer::Sdr,
            });
            app.controls.theme(app.config, dpi);
            for corner in FpsPosition::ALL.into_iter().skip(1) {
                app.config.fps_position = corner;
                let right = matches!(corner, FpsPosition::TopRight | FpsPosition::BottomRight);
                let lower = matches!(corner, FpsPosition::BottomLeft | FpsPosition::BottomRight);
                let mut previous = i32::MAX;
                for size in FpsSize::ALL {
                    app.config.fps_size = size;
                    app.arrange(width, height, dpi);
                    let image = bounds(window, app.controls.video);
                    let rect = bounds(window, fps);
                    let h = rect.bottom - rect.top;
                    let dx = if right { image.right - rect.right } else { rect.left - image.left };
                    let dy = if lower { image.bottom - rect.bottom } else { rect.top - image.top };
                    assert!(visible(fps) && dx > 0 && dx == dy && dx <= 16 * dpi / 96);
                    assert!(rect.left >= image.left && rect.right <= image.right);
                    assert!(rect.top >= image.top && rect.bottom <= image.bottom);
                    assert!(h < previous && rect.right - rect.left == h * 7);
                    previous = h;
                    assert_eq!(strings(fps, Role::FpsOverlay), ["60.0FPS/56.4FPS"]);
                    if width == 1280 && corner == FpsPosition::TopLeft && size == FpsSize::Small {
                        app.labels();
                        render(app, width, height, "fps-windowed");
                    }
                }
            }
        }
        app.config.language = Language::Es;
        app.last.live_output = (Some(120.), Some(59.94), false);
        app.update_output(now, true);
        assert_eq!(strings(fps, Role::FpsOverlay), ["120,0FPS/59,9FPS"]);
        assert_eq!(app.output_rates, "120,0 FPS   ·   1% Low 59,9");
        assert_eq!(app.source_rate(Rate::FPS_5994), "59,9 FPS");
        app.scrubbing = true;
        app.update_output(now, true);
        assert!(!visible(fps));
        app.scrubbing = false;
        app.update_output(now, true);
        assert!(visible(fps));
        app.update_output(now, false);
        assert!(!visible(fps));
        app.update_output(now, true);
        app.stop();
        assert!(!visible(fps));
    });
}

#[test]
fn warning_icon_tracks_the_fps_text_and_outlives_the_toast() {
    with_offscreen_app(w!("HalcyonRateWarningTest"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.config.generation_enabled = true;
        app.config.multiplier = 2;
        app.config.backend = Backend::Vfg;
        app.previous_status = "3840 × 1646   ·   NV12   ·   30.0 FPS   ·   SDR".to_owned();
        label(app.controls[STATUS], &app.previous_status);
        app.last.source = Some(crate::video::VideoFormat {
            width: 3840,
            height: 1646,
            rate: crate::video::Rate::FPS_5994,
            pixel: crate::video::PixelFormat::Nv12,
            full_range: false,
            transfer: Transfer::Sdr,
        });
        app.last.applied_settings = Some(app.worker_settings());
        app.last.active_backend = Some(Backend::Vfg);
        app.last.requested_multiplier = 2;
        app.last.target_fps = 60.0;
        let hint = app.controls[PERFORMANCE_HINT];
        let marker = app.controls[RATE_WARNING];
        let rates = app.controls[OUTPUT_RATES];
        let start = Instant::now();
        for step in 0..=50 {
            let at = start + Duration::from_millis(500 * step);
            let healthy = (27..=35).contains(&step) || step >= 40;
            app.last.live_output = (Some(if healthy { 60.0 } else { 32.25 }), Some(16.01), true);
            app.last.sampled_at = Some(at);
            app.last.presented += if healthy { 30 } else { 16 };
            app.last.interpolation_pairs += 15;
            app.update_output(at, true);
            if matches!(step, 24 | 50) {
                assert!(visible(marker));
                assert_eq!(visible(hint), step == 24);
                let id = if step == 24 { PERFORMANCE_HINT } else { RATE_WARNING };
                let fade = app.overlays.fade_start(id);
                if step == 50 {
                    let icon = bounds(window, marker);
                    app.animate_overlays(fade + Duration::from_millis(250));
                    assert_backing(marker, (icon.right - icon.left) / 2, 1, 95);
                }
                app.animate_overlays(fade + Duration::from_millis(500));
            }
            assert_eq!(visible(hint), (14..24).contains(&step), "toast {step}");
            assert_eq!(visible(marker), (14..50).contains(&step), "icon {step}");
            if step != 25 {
                continue;
            }
            assert_eq!(strings(marker, Role::RateWarning)[0], "⚠️性能受限，无法达到补帧目标");
            for (style, dpi, width, height, color) in
                [(Appearance::Light, 144, 1320, 750, 0x002e1dcc), (Appearance::Dark, 96, 1280, 760, 0x005349ff)]
            {
                app.config.appearance = style;
                app.controls.theme(app.config, dpi);
                app.labels();
                app.arrange(width, height, dpi);
                let icon = bounds(window, marker);
                let field = bounds(window, rates);
                assert_eq!(field.left - icon.right, 4 * dpi / 96);
                assert!((icon.bottom + icon.top - field.bottom - field.top).abs() <= 1);
                assert!(field.right - field.left >= measure(rates, &app.output_rates));
                assert_backing(marker, (icon.right - icon.left) / 2, 1, 191);
                assert!(
                    control_pixels(marker, 0..icon.right - icon.left, 0..icon.bottom - icon.top)
                        .iter()
                        .filter(|&&c| c == color)
                        .count()
                        > 25
                );
                render(app, width, height, &format!("rate-warning-{style:?}"));
            }
            app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
            app.arrange(1280, 760, 96);
            assert!(!visible(rates) && visible(marker));
            assert_eq!(bounds(window, marker).right, 1280 - 16);
            assert_backing(marker, 12, 1, 191);
            app.config.fps_position = FpsPosition::Off;
            let idle = app.fullscreen.as_ref().unwrap().last_motion + FULLSCREEN_TIMEOUT;
            app.update_fullscreen_ui(idle, None);
            app.animate_overlays(Instant::now() + Duration::from_millis(500));
            assert!(app.fullscreen.as_ref().unwrap().cursor_hidden);
            assert!(!visible(app.controls[FULLSCREEN_HINT]) && !visible(app.controls[FPS_OVERLAY]));
            assert!(visible(marker) && app.vfg_notice.limited());
            // Remain in idle fullscreen through the brief rebound and the
            // full five seconds of confirmed recovery checked above.
        }
        assert_eq!(app.vfg_notice.history.entries().count(), 1);
    });
}

#[test]
fn fullscreen_stays_clear_during_idle_vrr_fallback() {
    with_offscreen_app(w!("HalcyonIdleWarningTest"), |_, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.config.display_sync = DisplaySync::Vrr;
        app.config.fps_position = FpsPosition::Off;
        app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
        app.layout();
        let start = app.fullscreen.as_ref().unwrap().last_motion + FULLSCREEN_TIMEOUT;
        app.update_fullscreen_ui(start, None);
        app.animate_overlays(Instant::now() + Duration::from_millis(500));
        let icon = app.controls[RATE_WARNING];
        assert!(app.fullscreen.as_ref().unwrap().cursor_hidden && !visible(icon));
        app.last.applied_settings = Some(app.worker_settings());
        app.last.display_sync = Some(DisplaySync::Vrr);
        app.last.fullscreen = true;
        for step in 0..=12 {
            let at = start + Duration::from_secs(step);
            app.last.sampled_at = Some(at);
            app.last.presented += 60;
            app.last.tearing_supported = step == 12;
            app.update_output(at, true);
            app.animate_overlays(Instant::now() + Duration::from_millis(500));
            assert!(!visible(app.controls[PERFORMANCE_HINT]) && !visible(icon));
        }
    });
}

#[test]
#[ignore = "Requires D3D12, a staged VFG runtime next to the test executable and a 60 Hz or faster display"]
fn simulated_cadence_recovers_without_a_settings_change() {
    use crate::video::{BufferPool, CaptureFrame, VideoFormat};
    with_offscreen_app(w!("HalcyonRateRecoveryTest"), |window, state| {
        let format = VideoFormat {
            width: 960,
            height: 540,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Transfer::Sdr,
        };
        let feed = Arc::new(Feed::new(None));
        {
            let mut state = state.borrow_mut();
            let app = state.as_mut().unwrap();
            app.launch.display_hz = Some(60.0);
            app.config.dedup = DedupMode::Auto;
            app.config.display_sync = DisplaySync::Vsync;
            app.start_worker(feed.clone(), Instant::now(), None);
        }
        // A 60 Hz input changes from 60 unique pictures/s to 30. At the same
        // 2x setting the display can now meet the target. No pause or seek.
        let pool = BufferPool::default();
        let start = Instant::now();
        let mut transitions = Vec::new();
        let mut previous = (false, false);
        let mut pixels = Arc::new(pool.buffer(format.byte_len()));
        for sequence in 0..60 * 27 {
            let pts = format.rate.time(sequence);
            std::thread::sleep((start + pts).saturating_duration_since(Instant::now()));
            if sequence < 900 || sequence % 2 == 0 {
                let mut next = pool.buffer(format.byte_len());
                simulation::draw(&mut next.bytes, format, sequence);
                pixels = Arc::new(next);
            }
            feed.push(CaptureFrame {
                file_release: None,
                format,
                sequence,
                pts,
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels: pixels.clone(),
            });
            if sequence % 6 != 0 {
                continue;
            }
            unsafe {
                SendMessageW(window, WM_TIMER, Some(WPARAM(1)), None);
            }
            unsafe {
                SendMessageW(window, WM_TIMER, Some(WPARAM(overlays::TIMER)), None);
            }
            let state = state.borrow();
            let app = state.as_ref().unwrap();
            assert!(app.last.backend_error.is_empty(), "{}", app.last.backend_error);
            let current = (visible(app.controls[PERFORMANCE_HINT]), visible(app.controls[RATE_WARNING]));
            if current != previous {
                eprintln!(
                    "{pts:?} target {:.2} actual {:?} toast/icon {current:?}",
                    app.last.target_fps, app.last.live_output.0
                );
                transitions.push((pts, current));
                previous = current;
            }
        }
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.stop();
        assert_eq!(app.last.effective_multiplier, 2);
        assert_eq!(app.vfg_notice.history.entries().collect::<Vec<_>>(), [(crate::fallbacks::Reason::Refresh, 1)]);
        assert_eq!(
            transitions.iter().map(|&(_, state)| state).collect::<Vec<_>>(),
            [(true, true), (false, true), (false, false)],
            "{transitions:?}"
        );
        assert!(transitions[0].0 >= Duration::from_secs(7));
        // Model loading varies by adapter. Measure the toast from activation,
        // independently of when the input cadence changed.
        let toast = transitions[1].0 - transitions[0].0;
        assert!(toast.abs_diff(Duration::from_millis(5500)) <= Duration::from_millis(250), "{toast:?}");
        assert!(transitions[2].0 >= Duration::from_secs(20));
    });
}

#[test]
fn fullscreen_hint_fades_in_place_and_a_fresh_entry_cancels_the_old_timer() {
    with_offscreen_app(w!("HalcyonHintFadeTest"), |_, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        let hint = app.controls[FULLSCREEN_HINT];
        app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
        app.layout();
        let viewport = app.render_view;
        assert_backing(hint, 0, 0, 0);
        assert_backing(hint, 12, 12, 191);
        let r = bounds(app.window, hint);
        let brightest = || {
            control_pixels(hint, 0..r.right - r.left, 0..r.bottom - r.top).into_iter().map(|c| c & 255).max().unwrap()
        };
        assert!(brightest() > 220, "foreground should remain bright");
        app.fullscreen.as_mut().unwrap().hint_until = None;
        app.layout();
        let start = app.overlays.fade_start(FULLSCREEN_HINT);
        app.layout();
        assert_eq!(app.overlays.fade_start(FULLSCREEN_HINT), start);
        for (ms, alpha) in [(125, 143), (250, 96), (375, 48)] {
            app.animate_overlays(start + Duration::from_millis(ms));
            assert_backing(hint, 12, 12, alpha);
            assert_eq!(bounds(app.window, hint), r);
            assert_eq!(app.render_view, viewport);
            if ms == 250 {
                assert!((106..=125).contains(&brightest()));
            }
        }
        app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
        app.layout();
        app.animate_overlays(start + Duration::from_millis(501));
        assert!(visible(hint));
        assert_backing(hint, 12, 12, 191);
        app.fullscreen = None;
        app.layout();
        let exit = app.overlays.fade_start(FULLSCREEN_HINT);
        app.animate_overlays(exit + Duration::from_millis(499));
        assert!(visible(hint));
        app.animate_overlays(exit + Duration::from_millis(500));
        assert!(!visible(hint));
    });
}

#[test]
fn fullscreen_vsync_releases_the_hint_surface_regardless_of_driver_policy() {
    use crate::gpu::{VrrMode, VrrStatus};
    with_offscreen_app(w!("HalcyonComposedVsyncTest"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        let hint = app.controls[FULLSCREEN_HINT];
        let driver = VrrStatus {
            mode: Some(VrrMode::Fullscreen),
            supported: Some(true),
            possible: true,
            requested: false,
            active: false,
        };
        app.config.display_sync = DisplaySync::Vsync;
        app.config.fps_position = FpsPosition::Off;
        app.last.applied_settings = Some(app.worker_settings());
        app.last.fullscreen = true;
        app.last.tearing_supported = true;
        app.last.presented = 10;
        app.last.sampled_at = Some(Instant::now());
        app.last.driver_vrr = Some(driver);
        app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
        app.layout();
        app.update_output(Instant::now(), true);
        let viewport = bounds(window, app.controls.video);
        app.fullscreen.as_mut().unwrap().hint_until = None;
        app.layout();
        app.animate_overlays(app.overlays.fade_start(FULLSCREEN_HINT) + Duration::from_millis(500));
        assert!(!visible(hint));
        assert!(!app.vfg_notice.limited());
        assert!(!visible(app.controls[RATE_WARNING]) && !visible(app.controls[PERFORMANCE_HINT]));
        assert_eq!(bounds(window, app.controls.video), viewport);
        app.last.driver_vrr = None;
        app.update_output(Instant::now(), true);
        assert!(!visible(hint));

        for (mode, status) in [
            (DisplaySync::Vsync, VrrStatus { mode: None, active: true, ..driver }),
            (DisplaySync::Vrr, driver),
            (DisplaySync::Vsync, VrrStatus { mode: Some(VrrMode::Disabled), ..driver }),
            (DisplaySync::Vsync, VrrStatus { possible: false, supported: Some(false), ..driver }),
            (DisplaySync::Vsync, VrrStatus { mode: Some(VrrMode::WindowedAndFullscreen), ..driver }),
        ] {
            app.config.display_sync = mode;
            app.last.driver_vrr = Some(status);
            app.update_output(Instant::now(), true);
            assert!(!visible(hint));
        }
        app.fullscreen = None;
        app.layout();
        assert!(!visible(hint));
        app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
        app.layout();
        assert_backing(hint, 12, 12, 191);
    });
}

#[test]
fn fullscreen_hint_expires_once_and_only_pointer_motion_reveals_the_cursor() {
    with_offscreen_app(w!("HalcyonFullscreenIdleTest"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        let p = POINT { x: 100, y: 100 };
        let q = POINT { x: 101, y: 100 };
        let mut full = Fullscreen::new(0, RECT::default());
        let entered = full.last_motion;
        full.last_pointer = Some(p);
        app.fullscreen = Some(full);
        app.layout();
        app.update_timer();
        let hint = app.controls[FULLSCREEN_HINT];
        let viewport = app.render_view;
        assert!(visible(hint) && app.timer_active);
        assert_backing(hint, 12, 12, 191);
        let r = bounds(window, hint);
        let mut client = RECT::default();
        unsafe {
            GetClientRect(window, &mut client).unwrap();
        }
        assert!((r.left + r.right - client.right).abs() <= 1 && r.top > 0 && r.bottom < client.bottom / 4);
        let moved = entered + Duration::from_secs(4);
        app.update_fullscreen_ui(moved, Some(q));
        app.update_fullscreen_ui(entered + FULLSCREEN_TIMEOUT, Some(q));
        assert!(visible(hint));
        app.animate_overlays(Instant::now() + Duration::from_millis(500));
        assert!(!visible(hint) && !app.fullscreen.as_ref().unwrap().cursor_hidden);
        app.update_fullscreen_ui(moved + FULLSCREEN_TIMEOUT, Some(q));
        assert!(app.fullscreen.as_ref().unwrap().cursor_hidden);
        let later = moved + FULLSCREEN_TIMEOUT + Duration::from_secs(1);
        for stationary in [None, Some(q)] {
            app.update_fullscreen_ui(later, stationary);
            assert!(app.fullscreen.as_ref().unwrap().cursor_hidden);
        }
        app.update_fullscreen_ui(later, Some(p));
        assert!(!app.fullscreen.as_ref().unwrap().cursor_hidden && !visible(hint) && app.timer_active);
        app.update_fullscreen_ui(later + FULLSCREEN_TIMEOUT, Some(p));
        assert!(app.fullscreen.as_ref().unwrap().cursor_hidden);
        assert_eq!(app.render_view, viewport);
    });
}

#[test]
#[ignore = "Opens the modeless Settings window on a Windows desktop"]
fn settings_pages_versions_and_credit_groups_follow_the_open_player() {
    with_offscreen_app(w!("HalcyonSettingsTest"), |window, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        let dialog = || HWND(GetPropW(window, w!("Halcyon.Settings")).0);
        let child = |w, id| GetDlgItem(Some(w), id).unwrap();
        let caption = |w| strings(w, Role::Caption).remove(0);
        app.change(SETTINGS, 0);
        let about = dialog();
        assert!(!about.is_invalid());
        app.change(SETTINGS, 0);
        assert_eq!(dialog(), about);
        let body = child(about, 103);
        let version = child(about, 101);
        let boost = child(about, 102);
        let reserved = child(about, 106);
        let restore = child(about, 107);
        let heading = child(about, 105);
        assert_eq!(caption(heading), "录制");
        assert_eq!(caption(reserved), "录屏保存路径");
        assert_eq!(caption(restore), "恢复默认配置");
        assert!(visible(reserved) && !visible(restore) && !visible(body));
        let down = MSG { hwnd: child(about, 120), message: WM_KEYDOWN, wParam: WPARAM(0x28), ..MSG::default() };
        assert_ne!(dialog::hal_ui_settings_message(window, &down), 0);
        assert_eq!(caption(heading), "硬件");
        assert!(!visible(reserved) && visible(child(about, 117)) && !visible(restore));
        assert_eq!(caption(child(about, 116)), "运算显卡");
        let adapters = std::mem::take(&mut app.adapters);
        app.settings_dialog(false);
        assert_eq!(caption(child(about, 151)), "仅限CPU");
        app.adapters = adapters;
        app.settings_dialog(false);
        if !app.adapters.is_empty() {
            assert!(!caption(child(about, 151)).contains("仅限CPU"));
        }
        assert_eq!(caption(version), format!("Halcyon-Vision {}", env!("HALCYON_VERSION")));
        assert_eq!(caption(boost), format!("Halcyon Boost {}", crate::BOOST_VERSION));
        for (index, lang) in Language::ALL.into_iter().enumerate() {
            app.change_interface(WM_APPEARANCE, 1 + index % 2);
            app.change_interface(WM_COLOR_THEME, index % 2);
            SendMessageW(app.controls[LANGUAGE], CB_SETCURSEL, Some(WPARAM(index)), None);
            app.change(LANGUAGE, CBN_SELCHANGE as usize);
            assert_eq!(dialog(), about);
            let mut previous = -1;
            assert_eq!(caption(about), format!("{} · Halcyon-Vision", lang.text(Text::Settings)));
            let nav = bounds(window, app.controls[DASH_TAB]);
            for (i, key) in
                [Text::Recording, Text::Hardware, Text::Interface, Text::Restore, Text::About].into_iter().enumerate()
            {
                let tab = child(about, 120 + i as i32);
                SendMessageW(tab, BM_CLICK, None, None);
                let place = bounds(about, tab);
                assert!(place.top > previous && place.right < bounds(about, heading).left);
                previous = place.bottom;
                assert_eq!(SendMessageW(tab, BM_GETCHECK, None, None).0, 1);
                assert_eq!(place.right - place.left, nav.right - nav.left);
                assert_eq!(caption(tab), lang.settings_tab(key));
                assert!(measure(tab, &caption(tab)) < place.right - place.left, "{lang:?} category {i}");
                assert_eq!(caption(heading), lang.text(key));
                assert_eq!(visible(reserved), i == 0);
                for id in [116, 117, 118, 150, 151, 152] {
                    assert_eq!(visible(child(about, id)), i == 1);
                }
                assert_eq!(visible(child(about, 119)), i == 1 && !caption(child(about, 119)).is_empty());
                assert_eq!(caption(child(about, 150)), lang.text(Text::HardwareCodecs));
                assert_eq!(caption(child(about, 116)), lang.text(Text::ComputeGpu));
                for id in [108, 109, 130, 131, 132, 140, 141, 142, 143] {
                    assert_eq!(visible(child(about, id)), i == 2);
                }
                assert_eq!(visible(restore), i == 3);
                assert_eq!(visible(body), i == 4);
                assert_eq!(visible(version), i == 4);
            }
            for (id, key) in [
                (130, Text::System),
                (131, Text::Light),
                (132, Text::Dark),
                (140, Text::DefaultStyle),
                (141, Text::ViceCity),
                (142, Text::Cyberpunk),
                (143, Text::Zelda),
            ] {
                let button = child(about, id);
                let r = bounds(about, button);
                let inset = if id >= 140 { 111 } else { 31 };
                assert_eq!(caption(button), lang.text(key));
                assert!(
                    measure(button, &caption(button)) + inset * app.layout_dpi / 96 < r.right - r.left,
                    "{lang:?} {id}"
                );
            }
            let [a, b, c, d] = [140, 141, 142, 143].map(|id| bounds(about, child(about, id)));
            assert_eq!((a.left, b.right, a.top, c.top), (c.left, d.right, b.top, d.top));
            assert!(a.right < b.left && a.bottom < c.top && c.right < d.left);
            assert!(d.bottom < bounds(about, child(about, 1)).top);
            assert_eq!(caption(reserved), lang.text(Text::RecPath));
            assert_eq!(caption(restore), lang.text(Text::ResetDefaults));
            let r = bounds(about, restore);
            assert!(measure(restore, &caption(restore)) + r.bottom - r.top < r.right - r.left);
            assert_eq!(caption(boost), format!("Halcyon Boost {}", crate::BOOST_VERSION));
            assert_eq!(caption(app.controls[VFG_PERFORMANCE]), lang.text(Text::BoostAcceleration));
            assert_eq!(caption(child(about, 1)), lang.text(Text::Close));
            let (left, right, page) = (bounds(about, version), bounds(about, boost), bounds(about, body));
            assert!(left.right < right.left && left.top == right.top && left.bottom < page.top);
            assert!(page.bottom < bounds(about, child(about, 1)).top);
            let mut last = i32::MIN;
            for (id, key, entry) in [
                (110, Text::OpenSourceProjects, "FFmpeg"),
                (112, Text::Copyright, "NVIDIA"),
                (114, Text::SpecialThanks, "Likely7 — Veyra-NRVideo"),
            ] {
                let heading = child(body, id);
                let editor = child(body, id + 1);
                assert_eq!(caption(heading), lang.text(key));
                assert!(caption(editor).contains(entry));
                if id == 114 {
                    let thanks = caption(editor);
                    assert!(!thanks.contains('@'));
                    assert!(thanks.lines().map(str::to_ascii_lowercase).is_sorted());
                    assert!(thanks.contains("Eason Zhong — Key testing and feedback."));
                    assert!(thanks.contains("ShortFuse · RankFTW — DLSS NR"));
                }
                if id == 110 {
                    let projects = caption(editor);
                    for credit in ["chiaki-ng 1.10.1", "AGPL-3.0-only", "runtime/remote/source.zip", "Opus", "SDL 3"] {
                        assert!(projects.contains(credit), "Missing credit for {credit}");
                    }
                }
                assert_ne!(GetWindowLongW(editor, GWL_STYLE) & ES_READONLY, 0);
                let (h, e) = (bounds(body, heading), bounds(body, editor));
                assert!(h.top > last && h.bottom <= e.top && e.bottom > e.top);
                last = e.bottom;
            }
        }
        let mut esc = MSG { hwnd: child(about, 1), message: WM_KEYDOWN, wParam: WPARAM(0x1b), ..MSG::default() };
        assert_ne!(dialog::hal_ui_settings_message(window, &esc), 0);
        assert!(dialog().is_invalid());
        app.change(SETTINGS, 0);
        esc.hwnd = child(dialog(), 1);
        SendMessageW(esc.hwnd, BM_CLICK, None, None);
        assert!(dialog().is_invalid());
    });
}

#[test]
#[ignore = "Opens the modeless Settings window on a Windows desktop"]
fn settings_about_scroll_repaints_only_when_the_page_moves() {
    with_offscreen_app(w!("HalcyonAboutScrollTest"), |window, state| unsafe {
        state.borrow_mut().as_mut().unwrap().change(SETTINGS, 0);
        let about = HWND(GetPropW(window, w!("Halcyon.Settings")).0);
        SendMessageW(GetDlgItem(Some(about), 124).unwrap(), BM_CLICK, None, None);
        let body = GetDlgItem(Some(about), 103).unwrap();
        let fields = [110, 111, 112, 113, 114, 115].map(|id| GetDlgItem(Some(body), id).unwrap());
        let send = |message, value| {
            let event = MSG { hwnd: fields[3], message, wParam: WPARAM(value), ..MSG::default() };
            assert_ne!(dialog::hal_ui_settings_message(window, &event), 0);
        };
        let wheel = |delta: i16| send(WM_MOUSEWHEEL, (delta as u16 as usize) << 16);
        let flush = || {
            let _ = RedrawWindow(Some(about), None, None, RDW_UPDATENOW | RDW_ALLCHILDREN);
        };
        let idle = || {
            assert!(!GetUpdateRect(body, None, false).as_bool(), "stationary cards were invalidated");
            for field in fields {
                assert!(!GetUpdateRect(field, None, false).as_bool(), "stationary text was invalidated");
            }
        };
        // Exercise both work-area sizes regardless of the test monitor's resolution.
        let page = |height| {
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                nMax: 399,
                nPage: height,
                ..Default::default()
            };
            SetScrollInfo(body, SB_VERT, &info, true);
            flush();
        };
        page(400);
        idle();
        for delta in [120, -120, 60, -60] {
            wheel(delta);
            idle();
        }
        page(280);
        let tops = || fields.map(|w| bounds(body, w).top);
        let original = tops();
        wheel(120);
        wheel(-60);
        idle();
        wheel(-60);
        let offset = GetScrollPos(body, SB_VERT);
        assert_eq!(tops(), original.map(|y| y - offset));
        send(WM_KEYDOWN, 0x23); // End
        flush();
        assert_eq!(GetScrollPos(body, SB_VERT), 120);
        assert_eq!(tops(), original.map(|y| y - 120));
        wheel(-120);
        send(WM_KEYDOWN, 0x23);
        idle();
        send(WM_KEYDOWN, 0x24); // Home
        flush();
        assert_eq!(tops(), original);

        use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
        let mut bar = SCROLLBARINFO { cbSize: size_of::<SCROLLBARINFO>() as u32, ..Default::default() };
        GetScrollBarInfo(body, OBJID_VSCROLL, &mut bar).unwrap();
        let mut p = POINT {
            x: (bar.rcScrollBar.left + bar.rcScrollBar.right) / 2,
            y: bar.rcScrollBar.top + (bar.xyThumbTop + bar.xyThumbBottom) / 2,
        };
        let pack = |p: POINT| LPARAM((((p.y as u16 as u32) << 16) | p.x as u16 as u32) as isize);
        assert_eq!(SendMessageW(body, WM_NCHITTEST, None, Some(pack(p))).0, HTVSCROLL as isize);
        SendMessageW(body, WM_NCLBUTTONDOWN, Some(WPARAM(HTVSCROLL as usize)), Some(pack(p)));
        assert_eq!(GetCapture(), body);
        let _ = ScreenToClient(body, &mut p);
        p.y += (bar.rcScrollBar.bottom
            - bar.rcScrollBar.top
            - 2 * bar.dxyLineButton
            - (bar.xyThumbBottom - bar.xyThumbTop))
            / 2;
        SendMessageW(body, WM_MOUSEMOVE, Some(WPARAM(1)), Some(pack(p)));
        let moved = GetScrollPos(body, SB_VERT);
        assert!((55..=65).contains(&moved), "drag moved to {moved}");
        assert_eq!(tops(), original.map(|y| y - moved));
        p.y += 1000;
        SendMessageW(body, WM_LBUTTONUP, None, Some(pack(p)));
        assert_ne!(GetCapture(), body);
        assert_eq!(GetScrollPos(body, SB_VERT), 120);
        assert_eq!(tops(), original.map(|y| y - 120));
        SendMessageW(about, WM_CLOSE, None, None);
    });
}

#[test]
fn dashboard_leads_navigation_and_preserves_render_resolution() {
    with_offscreen_app(w!("HalcyonDashboardLayoutTest"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.previous_status = "1920 × 1080 · NV12 · 59.94 Hz · SDR".into();
        app.last.source = Some(crate::video::VideoFormat {
            width: 1920,
            height: 1080,
            rate: Rate::FPS_5994,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Transfer::Sdr,
        });
        for file in [false, true] {
            app.file = file.then(|| file_playback::Playback::paused_fixture(Duration::ZERO, Duration::from_secs(60)));
            for meters in [false, true] {
                app.meters_open = meters;
                for (w, h) in [(900, 540), (1280, 720), (1800, 570), (1920, 1080)] {
                    app.page = IMAGE_PAGE;
                    app.arrange(w, h, 96);
                    let expected = app.frame_size;
                    let panel = bounds(window, app.controls[HEADING]);
                    let preview = app.video_bounds;
                    app.page = DASH_PAGE;
                    app.arrange(w, h, 96);
                    assert_eq!(app.frame_size, expected);
                    assert_eq!(app.video_bounds, preview);
                    assert_eq!(bounds(window, app.controls[HEADING]), panel);
                    assert_eq!(
                        app.render_view,
                        Some(Viewport { width: expected.0 as u32, height: expected.1 as u32, fullscreen: false }),
                        "{w} × {h}, file={file}, meters={meters}"
                    );
                    assert!(visible(app.controls[DASH_BODY]));
                    assert!(bounds(window, app.controls[DASH_TAB]).bottom < bounds(window, app.controls[TAB]).top);
                }
            }
        }
        let dashboard_text = |app: &App| strings(app.controls[DASH_BODY], Role::Dashboard).join("");
        app.dashboard.get_mut().drawn = None;
        app.update_meters();
        assert_eq!(bounds(window, app.controls[DASH_BODY]).bottom, 1080 - 10);
        assert!(dashboard_text(app).contains("1% Low"));
        assert!(!dashboard_text(app).contains("P95"));
        assert!(!dashboard_text(app).contains("诊断详情"));
        render(app, 1920, 1080, "zh-Hans-Dark-dashboard-summary");
    });
}

#[test]
fn dashboard_and_header_share_the_windowed_low_and_hide_stale_readings() {
    with_offscreen_app(w!("HalcyonDashboardRatesTest"), |_, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.config.generation_enabled = false;
        app.page = DASH_PAGE;
        let now = Instant::now();
        app.start_worker(Arc::new(Feed::new(None)), now, None);
        app.controls.theme(app.config, 96);
        app.labels();
        app.previous_status = "1920 × 1080 · NV12 · 60.00 Hz · SDR".into();
        label(app.controls[STATUS], &app.previous_status);
        app.last.source = Some(crate::video::VideoFormat {
            width: 1920,
            height: 1080,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Transfer::Sdr,
        });
        app.last.signal = Signal::Live;
        app.last.output_size = [1920, 1080];
        app.arrange(1280, 760, 96);
        assert!(visible(app.controls[OUTPUT_RATES]) && visible(app.controls[DASH_BODY]));
        app.last.live_pacing =
            crate::statistics::PacingDetails { frame_low: Some(40.), longest_ms: Some(25.), stutters: Some(0) };
        // Both changes occur inside the normal dashboard redraw throttle.
        for low in [58.72, 56.39] {
            app.last.live_output = (Some(60.), Some(low), false);
            app.update_output(now, true);
            app.draw_dashboard(now, Default::default());
            let body = strings(app.controls[DASH_BODY], Role::Dashboard).join("");
            assert!(text_matches(app.controls[OUTPUT_RATES], &wide(&format!("60.0 FPS   ·   1% Low {low:.1}"))));
            assert!(body.contains(&format!("输出帧率  60.0  1% Low  {low:.1}")), "{body}");
            assert!(body.contains("逐帧 1% Low · 30 s  40.0 FPS"));
            assert!(body.contains("最长帧间隔 · 10 s  25.00 ms"));
            assert!(body.contains("卡顿次数 · 10 s  0 次"));
        }
        render(app, 1280, 760, "zh-Hans-live-pacing");
        app.last.live_output = (Some(59.94), None, true);
        app.update_output(now, true);
        app.draw_dashboard(now, Default::default());
        let body = strings(app.controls[DASH_BODY], Role::Dashboard).join("");
        assert_eq!(app.output_rates, "59.9 FPS   ·   1% Low —");
        assert!(body.contains("输出帧率  59.9  1% Low  —"), "{body}");
        app.last.live_submit_low = Some(56.39);
        app.update_output(now, true);
        app.draw_dashboard(now, Default::default());
        assert_eq!(app.output_rates, "59.9 FPS   ·   1% Low 56.4");
        assert!(strings(app.controls[DASH_BODY], Role::Dashboard).join("").contains("输出帧率  59.9  1% Low  56.4"));
        app.scrubbing = true;
        app.update_output(now, true);
        app.draw_dashboard(now, Default::default());
        let body = strings(app.controls[DASH_BODY], Role::Dashboard).join("");
        assert_eq!(app.output_rates, "— FPS   ·   1% Low —");
        assert!(body.contains("输出帧率  —  1% Low  —"));
        for label in ["逐帧 1% Low · 30 s", "最长帧间隔 · 10 s", "卡顿次数 · 10 s"] {
            assert!(body.contains(&format!("{label}  —")));
        }
        app.stop();
    });
}

#[test]
fn dashboard_has_one_latency_card_and_only_summary_fields() {
    with_offscreen_app(w!("HalcyonDashboardModulesTest"), |_, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.page = DASH_PAGE;
        app.rtx_probe = None;
        app.config = Settings {
            language: Language::Hans,
            generation_enabled: false,
            dedup: DedupMode::Off,
            ..Settings::default()
        };
        app.controls.theme(app.config, 96);
        app.labels();
        app.arrange(layout::MIN_WIDTH, layout::MIN_HEIGHT, 96);
        let snapshot = |app: &mut App| {
            app.dashboard.get_mut().drawn = None;
            let hardware = meters::HardwareSample {
                cpu: 10.,
                gpu: 20.,
                ram_used: 10 << 30,
                ram_total: 32 << 30,
                vram_used: 2 << 30,
                vram_total: 12 << 30,
            };
            app.draw_dashboard(Instant::now(), hardware);
            let body = app.controls[DASH_BODY];
            let mut scroll =
                SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_RANGE, ..Default::default() };
            unsafe {
                let _ = RedrawWindow(Some(body), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
                GetScrollInfo(body, SB_VERT, &mut scroll).unwrap();
            }
            (strings(body, Role::Dashboard).join(""), scroll.nMax)
        };
        let (idle, compact_height) = snapshot(app);
        assert!(idle.contains("本次回退与性能限制") && idle.contains("暂无记录"));
        use crate::fallbacks::Reason;
        for reason in [
            Reason::FileCost,
            Reason::Late,
            Reason::FileLate,
            Reason::BusyGeneration,
            Reason::BusyDisplay,
            Reason::AudioReset,
            Reason::AudioClock,
        ] {
            app.last.fallbacks.at_least(reason, 2844);
        }
        assert_eq!(snapshot(app).0, idle);
        app.vfg_notice.history.hit(Reason::Vrr);
        app.vfg_notice.history.hit(Reason::Refresh);
        app.vfg_notice.history.hit(Reason::Refresh);
        let (history, _) = snapshot(app);
        assert!(history.contains("VRR 不可用") && history.contains("目标帧率超过刷新率"));
        assert!(history.contains("≥ 5 s") && history.contains("2 次"));
        assert!(!history.contains("暂无记录") && !history.contains("2844"));
        if std::env::var_os("HALCYON_UI_SNAPSHOTS").is_some() {
            app.arrange(1280, 760, 96);
            render(app, 1280, 760, "fallback-history");
            app.arrange(layout::MIN_WIDTH, layout::MIN_HEIGHT, 96);
        }
        app.last.fallbacks = Default::default();
        app.vfg_notice.history = Default::default();
        assert!(idle.contains("CPU  10%\r\nGPU  20%\r\n内存  31%\r\n独立显存  17%"));
        assert!(idle.contains("补帧  关闭") && idle.contains("光流  关闭") && idle.contains("神经渲染  关闭"));
        assert!(idle.contains("自动白平衡  关闭") && idle.contains("RTX HDR  关闭"));

        app.config.generation_enabled = true;
        app.config.backend = Backend::Xess;
        app.config.xess_multiplier = 4;
        app.config.flow.enabled = true;
        app.config.video.upscaler = Upscaler::Vsr;
        app.config.video.vsr_model = VsrModel::HighBitrate;
        app.config.video.quality = 3;
        app.config.white_balance = WhiteBalance::Smart;
        app.config.reflex = ReflexMode::Boost;
        app.nr_editions = NrEdition::Compatible as u32;
        app.config.neural_rendering = true;
        app.config.set_nr_preset(NrEdition::Compatible, NrPreset::A);

        let (active, height) = snapshot(app);
        let (latency, modules) = active.split_once("\r\n输入\r\n").unwrap();
        assert_eq!(latency.matches("P50").count(), 1);
        for key in ["提交延迟", "上传与转换", "Intel XeSS-FG 呈现", "XeLL 等待", "白平衡分析", "RTX VSR", "NR"]
        {
            assert!(latency.contains(&format!("{key}  —")), "{latency}");
        }
        assert!(!modules.contains("P50") && !modules.contains(" ms") && !active.contains("P95"));
        let (input, frames) = modules.split_once("\r\n补帧  开启\r\n").unwrap();
        assert_eq!(input.lines().count(), 4);
        for label in ["输入源", "视频格式", "动态范围", "音频格式"] {
            assert!(input.contains(label));
        }
        let (frames, flow) = frames.split_once("\r\n光流  开启\r\n").unwrap();
        assert_eq!(frames, "算法  Intel XeSS-FG\r\n质量档位  —\r\n倍率  4×\r\nHalcyon Boost  关闭\r\n去重后帧率  —");
        let (flow, image) = flow.split_once("\r\n画质\r\n").unwrap();
        assert_eq!(flow, "算法  AMD FidelityFX\r\n光流分辨率比例  50%");
        let (image, sync) = image.split_once("\r\n同步\r\n").unwrap();
        assert_eq!(image, "上采样算法  RTX VSR\r\n自动白平衡  自适应\r\nRTX HDR  关闭");
        let (sync, nr) = sync.split_once("\r\n神经渲染  开启\r\n").unwrap();
        assert_eq!(sync, "延迟模式  均衡模式\r\n显示同步  垂直同步\r\nNVIDIA Reflex  关闭");
        assert_eq!(nr, "模型  兼容版\r\n模型预设  A\r\n风格预设  默认\r\n");
        assert!(height > compact_height);

        app.config.backend = Backend::Vfg;
        app.config.quality = 2;
        app.config.multiplier = 3;
        app.config.vfg_performance = true;
        app.config.flow_overlay = false;
        app.config.neural_rendering = false;
        app.config.video.upscaler = Upscaler::Off;
        app.config.white_balance = WhiteBalance::Off;
        let (vfg, _) = snapshot(app);
        assert!(vfg.contains("算法  NVIDIA VFG\r\n质量档位  高\r\n倍率  3×\r\nHalcyon Boost  开启"));
        assert!(vfg.contains("NVIDIA Reflex  开启") && vfg.contains("光流  关闭"));
        assert!(!vfg.contains("Intel XeSS-FG 呈现") && !vfg.contains("白平衡分析"));
        app.file = Some(file_playback::Playback::paused_fixture(Duration::ZERO, Duration::from_secs(60)));
        app.file_name = "演示视频.mkv".into();
        let (file, _) = snapshot(app);
        assert!(file.contains("输入源  演示视频.mkv") && file.contains("音频格式  无音轨"));
        assert!(!file.contains("采集拷贝") && file.contains("去重后帧率  —"));
    });
}

fn control_pixels(hwnd: HWND, xs: std::ops::Range<i32>, ys: std::ops::Range<i32>) -> Vec<u32> {
    control_pixels_on(hwnd, xs, ys, BLACKNESS)
}

// The difference between white and black underlays measures actual transmission,
// regardless of the theme, the color of the hint or the current animation frame.
fn assert_backing(hwnd: HWND, x: i32, y: i32, opacity: i32) {
    let sample = |bg| control_pixels_on(hwnd, x..x + 1, y..y + 1, bg)[0];
    let (white, black) = (sample(WHITENESS), sample(BLACKNESS));
    for shift in [0, 8, 16] {
        let channel = |color: u32| ((color >> shift) & 255u32) as i32;
        let actual = 255 - channel(white) + channel(black);
        assert!((actual - opacity).abs() <= 3, "alpha {actual} vs {opacity}, black {black:x}, white {white:x}");
    }
}

fn control_pixels_on(hwnd: HWND, xs: std::ops::Range<i32>, ys: std::ops::Range<i32>, bg: ROP_CODE) -> Vec<u32> {
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, xs.end, ys.end);
        ReleaseDC(None, screen);
        let old = SelectObject(dc, HGDIOBJ(bitmap.0));
        assert!(PatBlt(dc, 0, 0, xs.end, ys.end, bg).as_bool());
        SendMessageW(hwnd, WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), Some(LPARAM(PRF_CLIENT as isize)));
        let pixels = ys.flat_map(|y| xs.clone().map(move |x| GetPixel(dc, x, y).0)).collect();
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        pixels
    }
}

#[test]
fn player_icons_follow_monitor_dpi_and_the_brand_follows_the_toolbar() {
    use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;

    with_offscreen_app(w!("HalcyonAppIconTest"), |window, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        let monitor_dpi = GetDpiForWindow(window);
        for (appearance, dpi, surface) in [(Appearance::Light, 96, 0x00ffffff), (Appearance::Dark, 144, 0x00282320)] {
            app.config.appearance = appearance;
            app.layout_dpi = dpi;
            app.apply_theme();
            app.arrange(1920, 1080, dpi);
            for (slot, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
                let handle = SendMessageW(window, WM_GETICON, Some(WPARAM(slot as usize)), None);
                let mut info = ICONINFO::default();
                GetIconInfo(HICON(handle.0 as _), &mut info).unwrap();
                let mut bmp = BITMAP::default();
                let size = size_of::<BITMAP>() as i32;
                let copied = GetObjectW(HGDIOBJ(info.hbmColor.0), size, Some(ptr::from_mut(&mut bmp).cast()));
                let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
                let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
                assert_eq!(copied, size);
                let expected = GetSystemMetricsForDpi(metric, monitor_dpi);
                assert_eq!((bmp.bmWidth, bmp.bmHeight), (expected, expected));
            }
            let brand = app.controls[BRAND];
            let r = bounds(window, brand);
            let side = 32 * dpi / 96;
            let top = (r.bottom - r.top) / 2 - side / 2;
            let logo = || control_pixels(brand, 0..side, top..top + side);
            let pixels = logo();
            assert_eq!(pixels[0], surface, "rounded corner");
            let center = (side * side / 2) as usize;
            assert_eq!(pixels[center + (side * 5 / 16) as usize], 0x00ffffff, "H crossbar");
            assert_ne!(pixels[center + 1], surface, "icon background");
            // Sample the tile below the white H, away from the rounded corners.
            let sample = (side * (side * 7 / 8) + side / 2) as usize;
            let teal = |color: u32| (color >> 8 & 255) > (color & 255);
            assert!(teal(pixels[sample]), "Default toolbar logo");
            app.change_interface(WM_COLOR_THEME, Theme::ViceCity as usize);
            let vice = logo();
            assert!(!teal(vice[sample]), "Vice City toolbar logo");
            app.change_interface(WM_COLOR_THEME, Theme::Cyberpunk as usize);
            let cyber = logo();
            // The skyline crosses the bottom sample at some icon sizes.
            // Check the tile's yellow area rather than a single detail pixel.
            let yellow =
                cyber.iter().filter(|&&c| c & 255 > 220 && (c >> 8 & 255) > 200 && (c >> 16 & 255) < 90).count();
            assert!(
                yellow > cyber.len() / 3,
                "Cyberpunk at {dpi} dpi, {yellow} yellow pixels, sample {:x}",
                cyber[sample]
            );
            app.change_interface(WM_COLOR_THEME, Theme::Zelda as usize);
            let forest = logo();
            let gold =
                forest.iter().filter(|&&c| c & 255 > 190 && (c >> 8 & 255) > 140 && (c >> 16 & 255) < 185).count();
            assert!(
                teal(forest[sample]) && gold > forest.len() / 50 && forest != pixels,
                "Zelda at {dpi} dpi, {gold} gold pixels"
            );
            app.change_interface(WM_COLOR_THEME, Theme::Default as usize);
            assert!(logo() == pixels, "Switching back must restore the Default toolbar logo");
        }
    });
}

#[test]
fn dark_capture_controls_paint_distinct_resting_hover_and_disabled_fills() {
    with_offscreen_app(w!("HalcyonCaptureFillTest"), |window, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.change(TAB, BN_CLICKED as usize);
        // Exercise the available-device appearance with the simulated input.
        app.controls.field(INPUT, true);
        for id in [INPUT, RESOLUTION, REFRESH] {
            let control = app.controls[id];
            let r = bounds(window, control);
            let y = (r.bottom - r.top) / 2;
            let fill = || control_pixels(control, 4..5, y..y + 1)[0];
            app.controls.enable(id, true);
            SendMessageW(control, WM_MOUSELEAVE, None, None);
            assert_eq!(fill(), DARK_FIELD, "resting control {id}");
            SendMessageW(control, WM_MOUSEMOVE, None, Some(LPARAM(10 << 16 | 10)));
            assert_eq!(fill(), 0x00534b44, "hovered control {id}");
            app.controls.enable(id, false);
            assert_eq!(fill(), DARK_DISABLED_FIELD, "disabled control {id}");
            SendMessageW(control, WM_MOUSELEAVE, None, None);
            app.controls.enable(id, true);
        }
        let mut client = RECT::default();
        GetClientRect(window, &mut client).unwrap();
        render(app, client.right, client.bottom, "zh-Hans-Dark-capture-controls");
    });
}

#[test]
fn colored_buttons_highlight_the_entire_fill_only_when_enabled() {
    with_offscreen_app(w!("HalcyonAccentHoverTest"), |window, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.config.display_sync = DisplaySync::Vsync;
        app.config.hud = Hud::ALL;
        for theme in Theme::ALL {
            for appearance in [Appearance::Light, Appearance::Dark] {
                app.config.theme = theme;
                app.config.appearance = appearance;
                app.controls.theme(app.config, 96);
                let mut reference = None;
                for (page, source, name, ids) in [
                    (HUD_PAGE, Source::Card, "hud", &[HUD_ALL][..]),
                    (0, Source::Card, "capture", &[CAPTURE_APPLY, START, TAB]),
                    (0, Source::PlayStation, "pair", &[PAIR]),
                    (SYNC_PAGE, Source::Card, "sync", &[BALANCED, VSYNC]),
                    (NR_PAGE, Source::Card, "preset", &[NR_PRESET_A]),
                ] {
                    app.page = page;
                    app.source = source;
                    app.labels();
                    app.arrange(1280, 720, 96);
                    for &id in ids {
                        let button = app.controls[id];
                        assert!(visible(button), "hidden {id} on {name}");
                        if id == NR_PRESET_A {
                            app.controls.check(id, true);
                            app.controls.check(NR_PRESET_B, false);
                        }
                        let r = bounds(window, button);
                        let (width, y) = (r.right - r.left, (r.bottom - r.top) / 8);
                        // Sample both ends and the middle, above the icon and label.
                        let sample = || {
                            let row = control_pixels(button, 0..width, y..y + 1);
                            [1, 4, 7].map(|i| row[(width * i / 8) as usize])
                        };
                        let enter = || SendMessageW(button, WM_MOUSEMOVE, None, Some(LPARAM(10 << 16 | 10)));
                        let leave = || SendMessageW(button, WM_MOUSELEAVE, None, None);
                        app.controls.enable(id, true);
                        leave();
                        let normal = sample();
                        enter();
                        let hot = sample();
                        let expected = *reference.get_or_insert((normal[0], hot[0]));
                        assert_eq!(normal, [expected.0; 3], "rest {id} in {theme:?} / {appearance:?}");
                        assert_eq!(hot, [expected.1; 3], "hover {id} in {theme:?} / {appearance:?}");
                        for (a, b) in normal.into_iter().zip(hot) {
                            assert_ne!(a, b, "no hover for {id} in {theme:?} / {appearance:?}");
                        }
                        leave();
                        assert_eq!(sample(), normal);
                        app.controls.enable(id, false);
                        let disabled = sample();
                        assert_ne!(disabled, normal);
                        enter();
                        assert_eq!(sample(), disabled);
                        leave();
                        app.controls.enable(id, true);
                    }
                    render(app, 1280, 720, &format!("accent-{theme:?}-{appearance:?}-{name}"));
                }
            }
        }
    });
}

#[test]
fn capture_button_follows_the_worker_and_changes_its_icon() {
    with_offscreen_app(w!("HalcyonCaptureButton"), |window, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.launch.simulation = Some(Simulation { width: 960, height: 540, ..Simulation::default() });
        app.config.generation_enabled = false;
        app.change(TAB, 0);
        let button = app.controls[START];
        let button_icon = |app: &App, key, name| {
            assert!(visible(button) && enabled(button));
            let label = app.config.language.text(key);
            assert!(text_matches(button, &wide(label)));
            let r = bounds(window, button);
            let px = |n| (n * app.layout_dpi + 48) / 96;
            let left = (r.right - r.left - measure(button, label) - px(25)) / 2;
            let middle = (r.bottom - r.top) / 2;
            let pixels = control_pixels(button, left..left + px(20), middle - px(10)..middle + px(10));
            assert!(pixels.iter().any(|&color| color != pixels[0]), "missing icon for {label}");
            let mut rect = RECT::default();
            GetClientRect(window, &mut rect).unwrap();
            render(app, rect.right, rect.bottom, name);
            pixels
        };
        let start = button_icon(app, Text::Start, "capture-start");
        app.change(START, 0);
        assert!(app.worker.is_some());
        let stop = button_icon(app, Text::Stop, "capture-stop");
        assert!(start != stop);
        app.change(TAB + FLOW_PAGE, 0);
        assert!(!visible(button));
        app.change(TAB, 0);
        app.change(START, 0);
        assert!(app.worker.is_none());
        assert!(start == button_icon(app, Text::Start, "capture-stopped"));
    });
}

#[test]
fn unavailable_gpu_controls_are_locked_and_the_worker_follows_the_visible_backend() {
    with_offscreen_app(w!("HalcyonGpuFeaturesTest"), |_, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.config.reflex = ReflexMode::On;
        app.config.video.hdr = true;
        app.config.neural_rendering = true;
        app.config.generation_enabled = false;
        app.config.backend = Backend::Vfg;
        app.features = crate::gpu::Features { xess: true, ..Default::default() };
        app.nr_editions = 0;
        app.rtx_hdr_available = false;
        app.labels();
        let menu = app.controls[BACKEND];
        assert_eq!(selection(menu), Some(1));
        assert_eq!(SendMessageW(menu, CB_SETCURSEL, Some(WPARAM(0)), None).0, -1);
        assert_eq!(selection(menu), Some(1));
        assert!(enabled(app.controls[GENERATION]) && enabled(app.controls[MOTION]));
        for id in [QUALITY, VFG_PERFORMANCE, NR_ENABLE, NR, REFLEX, HDR, PEAK] {
            assert!(!enabled(app.controls[id]), "enabled {id}");
        }
        for id in [NR_ENABLE, REFLEX, HDR] {
            assert_eq!(SendMessageW(app.controls[id], BM_GETCHECK, None, None).0, 0);
            let before = app.config;
            app.change(id, 0);
            assert_eq!(app.config, before);
        }
        app.change(GENERATION, 0);
        let active = app.worker_settings();
        assert_eq!(active.active_backend(), Some(Backend::Xess));
        assert!(!active.neural_rendering && !active.video.hdr && !active.reflex.enabled());
        SendMessageW(app.controls[MULTIPLIER], CB_SETCURSEL, Some(WPARAM(1)), None);
        app.change(MULTIPLIER, CBN_SELCHANGE as usize);
        assert_eq!(app.config.xess_multiplier, 3);
        assert_eq!(app.config.multiplier, 2);
        app.features = Default::default();
        app.labels();
        for id in [GENERATION, BACKEND, MULTIPLIER, QUALITY, MOTION, VFG_PERFORMANCE] {
            assert!(!enabled(app.controls[id]), "enabled {id}");
        }
        assert_eq!(SendMessageW(app.controls[GENERATION], BM_GETCHECK, None, None).0, 0);
        app.change(GENERATION, 0);
        assert_eq!(app.worker_settings().active_backend(), None);
        app.features.memc = true;
        app.labels();
        assert_eq!(selection(menu), Some(2));
        for unavailable in 0..2 {
            assert_eq!(SendMessageW(menu, CB_SETCURSEL, Some(WPARAM(unavailable)), None).0, -1);
        }
        assert!(enabled(app.controls[QUALITY]));
        assert!(!enabled(app.controls[MULTIPLIER]) && !enabled(app.controls[MOTION]));
        assert_eq!(selection(app.controls[QUALITY]), Some(0));
        assert_eq!(SendMessageW(app.controls[QUALITY], CB_GETCOUNT, None, None).0, 2);
        SendMessageW(app.controls[QUALITY], CB_SETCURSEL, Some(WPARAM(1)), None);
        app.change(QUALITY, CBN_SELCHANGE as usize);
        let memc = app.worker_settings();
        assert_eq!(memc.active_backend(), Some(Backend::Memc));
        assert_eq!(memc.memc_preset, crate::settings::MemcPreset::Standard);
        assert_eq!((memc.selected_multiplier(), memc.xess_multiplier), (2, 3));
        supported_device(app);
        app.features.xess = false;
        app.config.backend = Backend::Xess;
        app.labels();
        assert_eq!(selection(menu), Some(0));
        assert_eq!(SendMessageW(menu, CB_SETCURSEL, Some(WPARAM(1)), None).0, -1);
        assert_eq!(app.worker_settings().active_backend(), Some(Backend::Vfg));
        for id in [GENERATION, NR_ENABLE, REFLEX, HDR] {
            assert!(enabled(app.controls[id]));
            assert_eq!(SendMessageW(app.controls[id], BM_GETCHECK, None, None).0, 1);
        }
    });
}

#[test]
fn playback_icons_follow_phase_and_keep_localized_names() {
    with_offscreen_app(w!("HalcyonPlaybackIconTest"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.file = Some(file_playback::Playback::paused_fixture(Duration::ZERO, Duration::from_secs(10)));
        app.labels();
        app.layout();
        for id in 76..=79 {
            assert!(unsafe { GetDlgItem(Some(window), id) }.is_err(), "unexpected export control {id}");
        }
        let button = app.controls[PLAY_PAUSE];
        let r = bounds(window, button);
        let h = r.bottom - r.top;
        let center = h / 4..h - h / 4;
        let actions = |app: &mut App| {
            let mut status = app.file.as_ref().unwrap().status();
            [(Phase::Paused, Text::Play), (Phase::Playing, Text::Pause), (Phase::Ended, Text::Replay)].map(
                |(phase, key)| {
                    status.phase = phase;
                    app.update_transport(&status, None);
                    let action = app.config.language.text(key);
                    assert!(text_matches(button, &wide(action)));
                    let pixels = control_pixels(button, center.clone(), center.clone());
                    assert!(pixels.iter().any(|&color| color != pixels[0]), "blank {action} icon");
                    pixels
                },
            )
        };
        let chinese = actions(app);
        assert!(chinese[0] != chinese[1] && chinese[1] != chinese[2] && chinese[0] != chinese[2]);
        let english = Language::ALL.iter().position(|&lang| lang == Language::En).unwrap();
        unsafe {
            SendMessageW(app.controls[LANGUAGE], CB_SETCURSEL, Some(WPARAM(english)), None);
        }
        app.change(LANGUAGE, CBN_SELCHANGE as usize);
        assert!(actions(app) == chinese, "changing language changed the painted icons");
        app.change(VIDEO_STOP, 0);
        assert!(app.file.is_none());
        for id in [PLAY_PAUSE, VIDEO_STOP, SPEED, TIMELINE, TIME] {
            assert!(!visible(app.controls[id]));
        }
    });
}

#[test]
fn thumb_follows_pointer_then_snaps_and_stays_inside_both_edges() {
    with_offscreen_app(w!("HalcyonContinuousDrag"), |window, state| unsafe {
        let bar = {
            let mut state = state.borrow_mut();
            let app = state.as_mut().unwrap();
            app.page = IMAGE_PAGE;
            app.config.video.upscaler = Upscaler::Fsr1;
            app.labels();
            app.controls.theme(app.config, 144);
            app.arrange(1920, 1080, 144);
            app.controls[FSR_ATTENUATION]
        };
        assert!(visible(bar) && enabled(bar));
        let rect = bounds(window, bar);
        let w = rect.right - rect.left;
        let y = (rect.bottom - rect.top) / 2;
        let mut track = RECT::default();
        SendMessageW(bar, TBM_GETCHANNELRECT, None, Some(LPARAM(ptr::from_mut(&mut track) as isize)));
        let center = (track.left + track.right) / 2;
        let point = |x: i32| LPARAM(((y << 16) | (x & 0xffff)) as isize);
        let row = || control_pixels(bar, 0..w, y - 6..y - 5);
        for (mouse, stop, tick) in [(center + 8, center, 10), (-18, track.left, 0), (w + 18, track.right, 20)] {
            SendMessageW(bar, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(point(center)));
            SendMessageW(bar, WM_MOUSEMOVE, Some(WPARAM(1)), Some(point(mouse)));
            let pixels = row();
            let thumb = |row: &[u32]| {
                // Ignore the dotted keyboard focus outline around the control.
                let first = row.iter().position(|&v| v == 0x007b870f).unwrap();
                let last = row.iter().rposition(|&v| v == 0x007b870f).unwrap();
                assert!(first > 0 && last + 1 < row.len());
                (first + last + 1) as i32 / 2
            };
            assert!(
                (thumb(&pixels) - mouse.clamp(track.left, track.right)).abs() <= 1,
                "mouse {mouse}, thumb {}, track {track:?}",
                thumb(&pixels)
            );
            SendMessageW(bar, WM_LBUTTONUP, None, Some(point(mouse)));
            assert_eq!(SendMessageW(bar, TBM_GETPOS, None, None).0, tick);
            assert!((thumb(&row()) - stop).abs() <= 1);
        }
    });
}

#[test]
fn enter_updates_the_painted_slider_for_nr_and_hdr_ranges() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_RETURN};
    with_offscreen_app(w!("HalcyonSliderCommit"), |window, state| unsafe {
        for (page, id, value) in [(NR_PAGE, NR_SKIN, 50), (IMAGE_PAGE, CONTRAST, -50), (IMAGE_PAGE, PEAK, 1600)] {
            let (bar, edit) = {
                let mut state = state.borrow_mut();
                let app = state.as_mut().unwrap();
                app.page = page;
                app.config.neural_rendering = true;
                app.config.nr_tuning.auto_skin_mask = true;
                app.config.video.hdr = true;
                app.labels();
                app.layout();
                (app.controls[id], app.controls[id + 1])
            };
            assert!(visible(bar) && enabled(bar));
            let _ = SetFocus(Some(edit));
            label(edit, &value.to_string());
            dispatch_ui_message(
                window,
                &MSG { hwnd: edit, message: WM_KEYDOWN, wParam: WPARAM(VK_RETURN.0 as usize), ..Default::default() },
            );
            assert_eq!(GetFocus(), window);
            assert_eq!(SendMessageW(bar, TBM_GETPOS, None, None).0, value as isize);
            let (_, _, (lo, hi)) = number_field(id + 1).unwrap();
            let r = bounds(window, bar);
            let mut track = RECT::default();
            SendMessageW(bar, TBM_GETCHANNELRECT, None, Some(LPARAM(ptr::from_mut(&mut track) as isize)));
            let x = track.left + (r.right - r.left - 2 * track.left) * (value - lo) / (hi - lo);
            let y = (r.bottom - r.top) / 2;
            let row = control_pixels(bar, 0..r.right - r.left, y..y + 1);
            assert_eq!(row[x as usize], 0x007b870f, "thumb at {value}");
            assert_eq!(row[(x + (r.right - r.left) / 8) as usize], 0x0050463f, "unfilled after {value}");
            assert_eq!(control_pixels(bar, x..x + 1, y - 4..y - 3), [0x007b870f]);
        }
    });
}

#[test]
fn reopening_language_immediately_keeps_the_committed_caption_and_first_row() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_HOME};
    with_offscreen_app(w!("HalcyonReopenLanguage"), |window, state| unsafe {
        let menu = state.borrow().as_ref().unwrap().controls[LANGUAGE];
        let list = combo_list(menu);
        let _ = SetFocus(Some(menu));
        let open = || {
            SendMessageW(menu, CB_SHOWDROPDOWN, Some(WPARAM(1)), None);
            assert!(combo_open(menu));
        };
        let key = |key| {
            SendMessageW(menu, WM_KEYDOWN, Some(WPARAM(key)), None);
        };
        for lang in Language::ALL.into_iter().rev().chain([Language::Es, Language::Hant]) {
            let index = lang.menu_index();
            open();
            let mut row = RECT::default();
            SendMessageW(list, LB_GETITEMRECT, Some(WPARAM(index)), Some(LPARAM(ptr::from_mut(&mut row) as isize)));
            let point = LPARAM((((row.top + row.bottom) / 2) << 16 | 10) as isize);
            SendMessageW(list, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(point));
            SendMessageW(list, WM_LBUTTONUP, None, Some(point));
            assert_eq!(state.borrow().as_ref().unwrap().config.language, lang);
            assert!(!combo_open(menu));
            let mut message = MSG::default();
            while PeekMessageW(&mut message, Some(window), WM_REFRESH_LANGUAGE, WM_REFRESH_LANGUAGE, PM_REMOVE)
                .as_bool()
            {
                DispatchMessageW(&message);
            }
            assert_eq!(selection(menu), Some(index), "closed language selection");
            let r = bounds(window, menu);
            let caption = || control_pixels(menu, 4..r.right - r.left - 4, 4..r.bottom - r.top - 4);
            let closed = caption();
            open();
            assert_eq!(selection(menu), Some(index));
            assert_eq!(SendMessageW(list, LB_GETTOPINDEX, None, None).0, 0);
            let selected = caption();
            assert!(closed == selected, "{lang:?} caption changed only when reopened");
            key(VK_HOME.0 as usize);
            state.borrow_mut().as_mut().unwrap().labels();
            assert_eq!(state.borrow().as_ref().unwrap().config.language, lang);
            assert!(selected == caption(), "temporary selection changed {lang:?} caption");
            key(VK_ESCAPE.0 as usize);
            assert_eq!(selection(menu), Some(index));
            assert_eq!(state.borrow().as_ref().unwrap().config.language, lang);
        }
    });
}

#[test]
fn reset_restores_capture_and_processing_and_preserves_ui() {
    with_offscreen_app(w!("HalcyonResetDefaults"), |window, state| {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.change(TAB, 0);
        app.config.neural_rendering = true;
        app.config.nr_revision = 7;
        app.config.nr_tuning.intensity = 47;
        app.config.nr_scale = 100;
        app.config.video.hdr = true;
        app.config.reflex = ReflexMode::On;
        app.config.display_sync = DisplaySync::Vrr;
        app.config.flow_overlay = true;
        app.config.adapter_key = 97;
        app.speed = 6;
        app.remote = crate::remote::Config {
            model: 1,
            keys: Some([3; 32]),
            host: "192.168.0.1".to_owned(),
            size: 2,
            fps: 1,
            bitrate: 1,
            codec: 1,
            pad: 0,
        };
        app.config.video.fsr_attenuation = 0;
        app.config.video.nis_sharpness = 100;
        app.config.memc_preset = MemcPreset::Standard;
        app.config.hud.subtitles = true;
        app.config.fps_position = FpsPosition::BottomRight;
        app.capture_preferences.selected = Some("another".into());
        app.capture_preferences
            .set("another".into(), CaptureSettings { audio: AudioChoice::Off, ..Default::default() });
        app.restore_defaults().unwrap();
        assert_eq!(app.config.display_sync, DisplaySync::Vsync);
        assert_eq!(app.config.adapter_key, 0);
        assert_eq!(app.speed, NORMAL_SPEED);
        assert!(
            app.remote
                == crate::remote::Config {
                    model: 1,
                    keys: Some([3; 32]),
                    host: "192.168.0.1".to_owned(),
                    ..Default::default()
                }
        );
        assert_eq!(unsafe { SendMessageW(app.controls[VSYNC], BM_GETCHECK, None, None) }.0, 1);
        assert_eq!((app.config.video.fsr_attenuation, app.config.video.nis_sharpness), (10, 50));
        assert_eq!(app.config.memc_preset, MemcPreset::Performance);
        assert_eq!((app.config.fps_position, app.config.hud.flags()), (FpsPosition::Off, 0));
        let c = &app.controls;
        assert_eq!(
            app.config,
            Settings {
                language: Language::Hans,
                appearance: Appearance::Dark,
                theme: Theme::Default,
                nr_revision: 8,
                ..app.defaults
            }
        );
        assert_eq!(app.capture_preferences.get("another"), CaptureSettings::default());
        assert_eq!(app.capture_preferences.selected, None);
        assert_eq!(app.capture_panel.as_ref().unwrap().read(window), CaptureSettings::default());
        for id in [INPUT, RESOLUTION, RATE, FORMAT, AUDIO] {
            assert_eq!(selection(c[id]), Some(0));
        }
        assert_eq!(strings(c[SETTINGS], Role::ToolbarIcon)[0], "设置");
        for (theme, surface) in [(Appearance::Dark, 0x00282320), (Appearance::Light, 0x00ffffff)] {
            app.config.appearance = theme;
            app.controls.theme(app.config, 144);
            app.labels();
            app.arrange(1920, 1080, 144);
            assert!(unsafe { GetDlgItem(Some(window), 12) }.is_err());
            let [brand, settings, language] = [BRAND, SETTINGS, LANGUAGE].map(|id| bounds(window, app.controls[id]));
            assert_eq!(language.left - settings.right, 12);
            assert!(brand.right < settings.left);
            assert_eq!(control_pixels(app.controls[SETTINGS], 0..1, 0..1), [surface]);
            let pixels = control_pixels(app.controls[SETTINGS], 11..43, 11..43);
            assert!(pixels.iter().any(|&color| color != pixels[0]));
            render(app, 1920, 1080, &format!("defaults-{theme:?}"));
        }
    });
}

#[test]
fn mouse_clicks_hide_focus_cues_and_tab_restores_them() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetFocus, SetFocus, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
    };

    let top_edge = |hwnd| control_pixels(hwnd, 32..64, 2..3);

    with_offscreen_app(w!("HalcyonFocusTest"), |window, state| unsafe {
        let control = |id| state.borrow().as_ref().unwrap().controls[id];
        let click = |hwnd| {
            for message in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
                let input = MSG {
                    hwnd,
                    message,
                    wParam: WPARAM(usize::from(message == WM_LBUTTONDOWN)),
                    lParam: LPARAM(10 << 16 | 10),
                    ..Default::default()
                };
                dispatch_ui_message(window, &input);
            }
        };
        let hidden = |hwnd| SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 as u32 & UISF_HIDEFOCUS != 0;
        let tab = || {
            let input =
                MSG { hwnd: GetFocus(), message: WM_KEYDOWN, wParam: WPARAM(VK_TAB.0 as usize), ..Default::default() };
            dispatch_ui_message(window, &input);
        };
        click(control(TAB + 1));
        let toggle = control(GENERATION);
        assert!(visible(toggle));
        for (key, language) in [(VK_DOWN, Language::Hant), (VK_UP, Language::Hans)] {
            let menu = control(LANGUAGE);
            let _ = SetFocus(Some(menu));
            SendMessageW(menu, CB_SHOWDROPDOWN, Some(WPARAM(1)), None);
            assert_ne!(SendMessageW(menu, CB_GETDROPPEDSTATE, None, None).0, 0);
            SendMessageW(menu, WM_KEYDOWN, Some(WPARAM(key.0 as usize)), None);
            SendMessageW(menu, WM_KEYDOWN, Some(WPARAM(VK_RETURN.0 as usize)), None);
            assert_eq!(state.borrow().as_ref().unwrap().config.language, language);
            let plain = top_edge(toggle);
            let before = state.borrow().as_ref().unwrap().config.generation_enabled;
            tab();
            assert!(!hidden(toggle));
            click(toggle);
            assert_eq!(GetFocus(), toggle);
            assert_ne!(state.borrow().as_ref().unwrap().config.generation_enabled, before);
            assert!(hidden(toggle));
            assert_eq!(top_edge(toggle), plain);
            tab();
            assert_ne!(GetFocus(), toggle);
            assert!(!hidden(GetFocus()));
            let _ = SetFocus(Some(toggle));
            assert_ne!(top_edge(toggle), plain);
            click(window);
            assert_eq!(top_edge(toggle), plain);
        }
        let menu = control(LANGUAGE);
        SendMessageW(menu, CB_SHOWDROPDOWN, Some(WPARAM(1)), None);
        SendMessageW(menu, WM_KEYDOWN, Some(WPARAM(VK_DOWN.0 as usize)), None);
        assert_eq!(state.borrow().as_ref().unwrap().config.language, Language::Hans);
        state.borrow_mut().as_mut().unwrap().labels();
        assert_eq!(selection(menu), Some(Language::Hant.menu_index()));
        SendMessageW(menu, WM_KEYDOWN, Some(WPARAM(VK_ESCAPE.0 as usize)), None);
        assert_eq!(selection(menu), Some(Language::Hans.menu_index()));
        assert_eq!(state.borrow().as_ref().unwrap().config.language, Language::Hans);
        SendMessageW(menu, CB_SHOWDROPDOWN, Some(WPARAM(1)), None);
        let list = combo_list(menu);
        let mut row = RECT::default();
        SendMessageW(
            list,
            LB_GETITEMRECT,
            Some(WPARAM(Language::En.menu_index())),
            Some(LPARAM(ptr::from_mut(&mut row) as isize)),
        );
        let point = LPARAM((((row.top + row.bottom) / 2) << 16 | 10) as isize);
        SendMessageW(list, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(point));
        SendMessageW(list, WM_LBUTTONUP, None, Some(point));
        assert_eq!(selection(menu), Some(Language::En.menu_index()));
        assert_eq!(state.borrow().as_ref().unwrap().config.language, Language::En);
        let video = state.borrow().as_ref().unwrap().controls.video;
        for background in [window, control(HEADING), control(EMPTY), video] {
            tab();
            assert!(IsChild(window, GetFocus()).as_bool());
            assert!(!hidden(GetFocus()));
            click(background);
            assert_eq!(GetFocus(), window);
            assert!(hidden(toggle));
        }
        click(control(TAB + IMAGE_PAGE));
        click(control(HDR));
        let edit = control(PEAK + 1);
        click(edit);
        assert_eq!(GetFocus(), edit);
        label(edit, "1040");
        click(window);
        assert_eq!(state.borrow().as_ref().unwrap().config.video.peak, 1040);
    });
}

#[test]
fn sidebar_clicks_leave_the_player_and_toolbar_untouched() {
    use std::cell::Cell;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

    unsafe extern "system" fn watch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, data: usize) -> LRESULT {
        unsafe {
            if matches!(
                msg,
                WM_SETTEXT
                    | WM_ENABLE
                    | WM_WINDOWPOSCHANGING
                    | WM_SETREDRAW
                    | WM_PAINT
                    | BM_SETCHECK
                    | CB_RESETCONTENT
                    | CB_SETCURSEL
                    | TBM_SETPOS
            ) {
                let count = &*(data as *const Cell<usize>);
                count.set(count.get() + 1);
            }
            DefSubclassProc(hwnd, msg, wp, lp)
        }
    }

    with_offscreen_app(w!("HalcyonRedrawTest"), |window, state| unsafe {
        let initial = state.borrow();
        let app = initial.as_ref().unwrap();
        let c = &app.controls;
        for id in [TAB, HDR, GENERATION, START, STREAM_STOP, PLAY_PAUSE, PERFORMANCE, FULLSCREEN] {
            assert_eq!(GetWindowLongW(c[id], GWL_STYLE) & BS_TYPEMASK, BS_OWNERDRAW);
        }
        let watched = [
            c[BRAND],
            c[LANGUAGE],
            c[SETTINGS],
            c[EMPTY],
            c[STREAM_STOP],
            c[PLAY_PAUSE],
            c[FULLSCREEN],
            c[PERFORMANCE],
            c[METERS],
            c[TIME],
            c[TIMELINE],
            c[STATUS],
            c.video_area,
            c.video,
        ];
        let writes = Cell::new(0usize);
        for hwnd in watched {
            assert!(SetWindowSubclass(hwnd, Some(watch), 99, &writes as *const _ as usize).as_bool());
        }
        let split = bounds(window, c[EMPTY]).right;
        let dpi = app.layout_dpi;
        let menu = c[UPSCALER];
        drop(initial);
        let list = combo_list(menu);
        let mut r = RECT::default();
        assert_ne!(
            SendMessageW(
                list,
                LB_GETITEMRECT,
                Some(WPARAM(Upscaler::Vsr as usize)),
                Some(LPARAM(ptr::from_mut(&mut r) as isize))
            )
            .0,
            -1
        );
        let point = LPARAM((((r.top + r.bottom) / 2) << 16 | 10) as isize);
        assert_eq!(SendMessageW(list, LB_ITEMFROMPOINT, None, Some(point)).0, Upscaler::Vsr as isize);
        for msg in [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP] {
            SendMessageW(list, msg, None, Some(point));
        }
        assert_eq!(selection(menu), Some(Upscaler::Off as usize));
        for (msg, wp, expected) in [
            (WM_KEYDOWN, 0x28, Upscaler::Fsr1),
            (WM_KEYDOWN, 0x26, Upscaler::Off),
            (WM_MOUSEWHEEL, 0xff88_0000, Upscaler::Fsr1),
            (WM_MOUSEWHEEL, 0x0078_0000, Upscaler::Off),
            (WM_CHAR, 'R' as usize, Upscaler::Off),
        ] {
            SendMessageW(menu, msg, Some(WPARAM(wp)), None);
            assert_eq!(selection(menu), Some(expected as usize), "input {msg} / {wp}");
            assert_eq!(state.borrow().as_ref().unwrap().config.video.upscaler, expected);
        }
        for _ in 0..10 {
            for id in [
                TAB + 1,
                GENERATION,
                GENERATION,
                TAB + FLOW_PAGE,
                TAB + SYNC_PAGE,
                REFLEX,
                REFLEX,
                TAB + IMAGE_PAGE,
                HDR,
                HDR,
                TAB + IMAGE_PAGE,
            ] {
                let button = state.borrow().as_ref().unwrap().controls[id];
                let before = SendMessageW(button, BM_GETCHECK, None, None).0;
                SendMessageW(button, BM_CLICK, None, None);
                let current = state.borrow();
                let app = current.as_ref().unwrap();
                if (TAB..=LAST_TAB).contains(&id) {
                    assert_eq!(app.page, id - TAB);
                } else {
                    assert_ne!(SendMessageW(button, BM_GETCHECK, None, None).0, before);
                }
                assert_eq!(visible(app.controls[BACKEND]), app.page == 1);
                assert_eq!(visible(app.controls[FLOW]), app.page == FLOW_PAGE);
                assert_eq!(visible(app.controls[UPSCALER]), app.page == IMAGE_PAGE);
                assert_eq!(visible(app.controls[PEAK]), app.page == IMAGE_PAGE && app.config.video.hdr);
                let mut dirty = RECT::default();
                if GetUpdateRect(window, Some(&mut dirty), false).as_bool() {
                    assert!(dirty.left >= split, "click {id} invalidated the player: {dirty:?}");
                }
                for hwnd in watched {
                    assert!(!GetUpdateRect(hwnd, None, false).as_bool(), "click {id} dirtied {:?}", GetDlgCtrlID(hwnd));
                }
                let _ = RedrawWindow(Some(window), None, None, RDW_UPDATENOW | RDW_ALLCHILDREN);
                assert_eq!(writes.get(), 0, "click {id} touched the player or toolbar");
            }
        }
        for hwnd in watched {
            let _ = RemoveWindowSubclass(hwnd, Some(watch), 99);
        }
        eprintln!("110 sidebar clicks at 3840×2054, {dpi} dpi: zero unrelated control updates");
    });
}

#[test]
fn localized_native_controls_fit() {
    let instance = unsafe { GetModuleHandleW(None).unwrap().into() };
    register(instance);
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            1280,
            800,
            None,
            None,
            Some(instance),
            None,
        )
        .unwrap()
    };
    let mut settings = Settings::simulation();
    settings.theme = Theme::Default;
    settings.flow.enabled = true;
    settings.flow.provider = FlowProvider::Dis;
    let launch = Launch {
        mock_device: true,
        simulation: Some(Simulation::default()),
        settings: Some(settings),
        ..Launch::default()
    };
    let mut app = App::new(window, launch, Instant::now()).unwrap();
    supported_device(&mut app);
    let mut issues = std::collections::BTreeSet::new();
    let mut count = 0;
    for dpi in [72, 96, 120, 144, 168, 192] {
        for theme in Appearance::ALL {
            app.config.appearance = theme;
            for lang in Language::ALL {
                app.config.language = lang;
                let dark = app.controls.theme(app.config, dpi);
                if theme != Appearance::System {
                    assert_eq!(dark, theme == Appearance::Dark);
                }
                for page in 0..17 {
                    app.page = match page {
                        0 | 1 => page,
                        13 => 1,
                        3 => SYNC_PAGE,
                        11 | 12 => FLOW_PAGE,
                        14 => NR_PAGE,
                        15 => DASH_PAGE,
                        16 => HUD_PAGE,
                        _ => IMAGE_PAGE,
                    };
                    app.config.neural_rendering = page == 14;
                    app.config.flow_overlay = page == 12;
                    app.config.backend = if matches!(page, 11 | 13) { Backend::Xess } else { Backend::Vfg };
                    app.meters_open = matches!(page, 0 | 3 | 4 | 5 | 7 | 9);
                    app.file = (page == 4).then(|| {
                        file_playback::Playback::paused_fixture(Duration::from_secs(34), Duration::from_secs(132))
                    });
                    app.config.dedup = if page == 1 { DedupMode::Auto } else { DedupMode::Off };
                    app.vsr_available = page != 5;
                    app.config.video.upscaler = match page {
                        5 => Upscaler::Nis,
                        7 | 8 => Upscaler::Ngu,
                        9 => Upscaler::Fsr1,
                        10 => Upscaler::Off,
                        _ => Upscaler::Vsr,
                    };
                    app.ngu_imported = page != 8;
                    app.config.video.hdr = matches!(page, 2 | 7 | 9);
                    app.config.white_balance =
                        if matches!(page, 2 | 7 | 9) { WhiteBalance::Smart } else { WhiteBalance::Off };
                    app.hdr_available = page != 5;
                    app.prepare_capture();
                    app.labels();
                    if page == 1 {
                        assert_eq!(
                            strings(app.controls[VFG_PERFORMANCE], Role::Toggle)[0],
                            lang.text(Text::BoostAcceleration)
                        );
                    }
                    app.previous_status =
                        if let Some(status) = app.file.as_ref().map(file_playback::Playback::status) {
                            app.update_transport(&status, None);
                            "1920 × 1080   ·   NV12   ·   24.0 FPS   ·   SDR"
                        } else {
                            "3840 × 2160   ·   NV12   ·   59.94 Hz   ·   HDR10"
                        }
                        .to_owned();
                    label(app.controls[STATUS], &app.previous_status);
                    app.last.source = Some(crate::video::VideoFormat {
                        width: 3840,
                        height: 2160,
                        rate: crate::video::Rate::FPS_5994,
                        pixel: crate::video::PixelFormat::Nv12,
                        full_range: false,
                        transfer: Transfer::Sdr,
                    });
                    label(app.controls[OUTPUT_RATES], "59.9 FPS   ·   1% Low 57.8");
                    app.draw_meters([2.4, 7.9, 13.6, 9.2, 58.3, 63.0], true, app.flow_meter(), 60.0);
                    for (w, h) in [(layout::MIN_WIDTH, layout::MIN_HEIGHT), (1024, 620), (1280, 760), (2560, 1440)] {
                        if w == 2560 && !matches!(page, 4 | 10) {
                            continue;
                        }
                        let (width, height) = (w * dpi / 96, h * dpi / 96);
                        unsafe {
                            SetWindowPos(window, None, 0, 0, width, height, SWP_NOACTIVATE | SWP_NOZORDER).unwrap();
                        }
                        app.arrange(width, height, dpi);
                        audit(&app, width, height, dpi, &mut issues);
                        if page == 14 && w == layout::MIN_WIDTH {
                            label(app.controls[HINT], "Preset A · NGX 0xBAD00005");
                            app.arrange(width, height, dpi);
                            audit(&app, width, height, dpi, &mut issues);
                            app.labels();
                            app.arrange(width, height, dpi);
                        }
                        if w == layout::MIN_WIDTH && page == 0 {
                            let available = bounds(window, app.controls[INPUT]).right
                                - bounds(window, app.controls[INPUT]).left
                                - 41 * dpi / 96;
                            for key in [Text::NoInput, Text::AudioUnavailable] {
                                if measure(app.controls[INPUT], lang.text(key)) > available {
                                    issues.insert(format!("{} unavailable device label at {dpi} dpi", lang.locale()));
                                }
                            }
                        }
                        count += 1;
                        if dpi == 96
                            && ((w == 1280 && lang == Language::Hans && theme != Appearance::System)
                                || (w == layout::MIN_WIDTH && theme == Appearance::Dark))
                        {
                            render(&app, width, height, &format!("{}-{theme:?}-{page}-{w}", lang.locale()));
                            if w == 1280 && matches!(page, 0 | 4) && theme == Appearance::Light {
                                app.fullscreen = Some(Fullscreen::new(0, RECT::default()));
                                app.arrange(width, height, dpi);
                                let name = if page == 0 {
                                    "zh-Hans-Light-fullscreen-idle"
                                } else {
                                    "zh-Hans-Light-fullscreen"
                                };
                                render(&app, width, height, name);
                                app.fullscreen = None;
                                app.arrange(width, height, dpi);
                                app.animate_overlays(Instant::now() + Duration::from_millis(500));
                            }
                        }
                        if w == 2560 && dpi == 96 && lang == Language::Hans && theme == Appearance::Dark {
                            render(&app, width, height, &format!("zh-Hans-Dark-{page}-2560"));
                        }
                        if dpi == 144
                            && w == 1280
                            && lang == Language::Hans
                            && (theme == Appearance::Dark || (theme == Appearance::Light && matches!(page, 1 | 11)))
                        {
                            render(&app, width, height, &format!("zh-Hans-{theme:?}-{page}-144dpi"));
                        }
                        if dpi == 144 && w == 1280 && lang == Language::Hans && page == 5 && theme != Appearance::System
                        {
                            render(&app, width, height, &format!("zh-Hans-{theme:?}-upscaler-open"));
                        }
                    }
                }
            }
        }
    }
    eprintln!("Audited {count} native layouts across 10 languages");
    drop(app);
    unsafe {
        DestroyWindow(window).unwrap();
    }
    assert!(
        issues.is_empty(),
        "{} layout issues:\n{}",
        issues.len(),
        issues.into_iter().collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn pairing_fields_center_the_native_caret_and_keep_the_full_hit_box() {
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    with_offscreen_app(w!("HalcyonPairCaretTest"), |window, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.launch.simulation = None;
        app.source = Source::PlayStation;
        app.page = 0;
        let thread = GetWindowThreadProcessId(window, None);
        let scales = [96, 120, 144, 168, 192].map(|dpi| (dpi, Appearance::Dark, Theme::Default, DARK_FIELD));
        for (dpi, appearance, theme, field) in scales.into_iter().chain([
            (144, Appearance::Light, Theme::Default, 0x00eee9e4),
            (144, Appearance::Dark, Theme::ViceCity, 0x00513037),
            (144, Appearance::Light, Theme::ViceCity, 0x00f9e8ed),
        ]) {
            app.config.appearance = appearance;
            app.config.theme = theme;
            app.controls.theme(app.config, dpi);
            for (id, value) in
                [(HOST, "192.168.10.42"), (PAIR_ID, "AQIDBAUGBwg="), (PAIR_PIN, "01234567"), (PASSCODE, "0123")]
            {
                app.remote.keys = (id == PASSCODE).then_some([1; 32]);
                app.labels();
                app.arrange(1280 * dpi / 96, 800 * dpi / 96, dpi);
                let edit = app.controls[id];
                let mut outer = RECT::default();
                GetWindowRect(edit, &mut outer).unwrap();
                label(edit, "");
                let client = || {
                    let mut rect = RECT::default();
                    GetClientRect(edit, &mut rect).unwrap();
                    let mut origin = POINT::default();
                    assert!(ClientToScreen(edit, &mut origin).as_bool());
                    (origin, rect)
                };
                let resting = client();
                // Sample across the centered glyphs, avoiding a slow GetPixel scan of the whole field.
                let mid = resting.1.right / 2;
                let pixels = || control_pixels(edit, mid - 16..mid + 16, 0..resting.1.bottom);
                assert!(pixels().iter().all(|&c| c == field), "blank edit {id} at {dpi} DPI");
                // The margins must focus the same single-line editor without resizing it.
                for y in [outer.top + 1, outer.bottom - 2] {
                    let x = (outer.left + outer.right) / 2;
                    let point = |x: i32, y: i32| LPARAM(((y << 16) | (x & 0xffff)) as isize);
                    assert_eq!(SendMessageW(edit, WM_NCHITTEST, None, Some(point(x, y))).0, HTCLIENT as isize);
                    let pos = point(x - resting.0.x, y - resting.0.y);
                    SendMessageW(edit, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(pos));
                    SendMessageW(edit, WM_LBUTTONUP, None, Some(pos));
                    assert_eq!(GetFocus(), edit);
                    assert_eq!(client(), resting, "focus changed edit {id} at {dpi} DPI");
                    assert!(pixels().iter().all(|&c| c == field), "focused edit {id} at {dpi} DPI");
                    let _ = SetFocus(Some(window));
                    assert_eq!(client(), resting, "blur changed edit {id} at {dpi} DPI");
                }
                let _ = SetFocus(Some(edit));
                assert_eq!(GetFocus(), edit);
                for text in ["", value] {
                    label(edit, text);
                    SendMessageW(edit, EM_SETSEL, Some(WPARAM(text.len())), Some(LPARAM(text.len() as isize)));
                    let mut gui = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
                    GetGUIThreadInfo(thread, &mut gui).unwrap();
                    assert_eq!(gui.hwndCaret, edit);
                    let mut origin = POINT::default();
                    assert!(ClientToScreen(edit, &mut origin).as_bool());
                    let caret = gui.rcCaret;
                    let delta = 2 * origin.y + caret.top + caret.bottom - outer.top - outer.bottom;
                    assert!(delta.abs() <= 2, "edit {id}, {dpi} DPI, offset {delta}/2 px, caret {caret:?}");
                    if text.is_empty() {
                        assert!((2 * (origin.x + caret.left) - outer.left - outer.right).abs() <= 4);
                    }
                }
                let filled = pixels();
                assert!(filled.iter().any(|&c| c != field), "missing text in edit {id} at {dpi} DPI");
                let _ = SetFocus(Some(window));
                assert_eq!(client(), resting);
                assert!(pixels() == filled, "text moved on blur in edit {id} at {dpi} DPI");
                if matches!(id, PAIR_PIN | PASSCODE) {
                    label(edit, &"9".repeat(value.len()));
                    assert!(pixels() == filled, "digits were unmasked in edit {id} at {dpi} DPI");
                }
                label(edit, "");
            }
        }
    });
}

#[test]
fn source_panels_fit_and_keep_their_own_controls() {
    with_offscreen_app(w!("HalcyonSourcesTest"), |window, state| unsafe {
        let mut state = state.borrow_mut();
        let app = state.as_mut().unwrap();
        app.launch.simulation = None;
        app.page = 0;
        app.source = Source::Choose;
        app.labels();
        app.layout();
        assert_eq!(selection(app.controls[SOURCE]), None);
        assert_eq!(app.config.language.text(Text::SignalSource), "输入源");
        assert!(PICKS.iter().all(|id| visible(app.controls[*id])));
        assert_eq!(strings(app.controls[PICK_STREAM], Role::SourceCard), ["PS 串流"]);
        assert_eq!(strings(app.controls[SOURCE], Role::Choice)[2], "PS 串流");
        app.change(PICK_STREAM, 0);
        assert!(visible(app.controls[PAIR_ID]) && visible(app.controls[IMPORT]));
        assert!(!visible(app.controls[INPUT]) && !visible(app.controls[STREAM]));
        label(app.controls[PAIR_PIN], "00001234");
        SendMessageW(app.controls[SOURCE], CB_SETCURSEL, Some(WPARAM(1)), None);
        app.change(SOURCE, CBN_SELENDOK as usize);
        assert!(visible(app.controls[INPUT]) && visible(app.controls[CAPTURE_APPLY]));
        assert!(strings(app.controls[PAIR_PIN], Role::Number)[0].is_empty());
        assert_eq!(app.source, Source::Card);
        app.change(PICK_STREAM, 0);
        let mut issues = std::collections::BTreeSet::new();
        for dpi in [72, 96, 120, 144, 168, 192] {
            let mut toolbar_width = None;
            for lang in Language::ALL {
                app.config.language = lang;
                app.controls.theme(app.config, dpi);
                for (name, source, paired) in [
                    ("choose", Source::Choose, false),
                    ("pair", Source::PlayStation, false),
                    ("stream", Source::PlayStation, true),
                    ("video", Source::Video, false),
                    ("capture", Source::Card, false),
                ] {
                    app.source = source;
                    app.remote.keys = paired.then_some([1; 32]);
                    app.file = (source == Source::Video).then(|| {
                        file_playback::Playback::paused_fixture(Duration::from_secs(5), Duration::from_secs(100))
                    });
                    app.labels();
                    if let Some(status) = app.file.as_ref().map(file_playback::Playback::status) {
                        app.update_transport(&status, None);
                    }
                    for (w, h) in [(880, 500), (1280, 800)] {
                        let (width, height) = (w * dpi / 96, h * dpi / 96);
                        SetWindowPos(window, None, 0, 0, width, height, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER)
                            .unwrap();
                        app.arrange(width, height, dpi);
                        audit(app, width, height, dpi, &mut issues);
                        for id in [SOURCE, LANGUAGE] {
                            let r = bounds(window, app.controls[id]);
                            let width = r.right - r.left;
                            assert_eq!(*toolbar_width.get_or_insert(width), width, "{lang:?} {dpi} {id}");
                        }
                        assert_eq!(visible(app.controls[PICK_CARD]), app.file.is_none());
                        assert_eq!(visible(app.controls[SPEED]), source == Source::Video);
                        assert_eq!(visible(app.controls[VIDEO_STOP]), source == Source::Video);
                        assert_eq!(visible(app.controls[AUDIO_TRACK]), source == Source::Video);
                        if source == Source::Video {
                            assert_eq!(
                                strings(app.controls[SPEED], Role::Choice),
                                ["×0.5", "×0.75", "×1.0", "×1.25", "×1.5", "×1.75", "×2.0"]
                            );
                            let [play, stop, speed] =
                                [PLAY_PAUSE, VIDEO_STOP, SPEED].map(|id| bounds(window, app.controls[id]));
                            assert!(play.right < stop.left && stop.right < speed.left && speed.top == play.top);
                            assert!(!enabled(app.controls[AUDIO_TRACK]));
                            assert_eq!(strings(app.controls[AUDIO_TRACK], Role::Choice), [lang.text(Text::NoAudio)]);
                        }
                        assert_eq!(visible(app.controls[STREAM]), paired);
                        assert_eq!(visible(app.controls[START]), source == Source::Card);
                        assert_eq!(visible(app.controls[PLAY_PAUSE]), source == Source::Video);
                        if source == Source::Card {
                            let start = bounds(window, app.controls[START]);
                            let apply = bounds(window, app.controls[CAPTURE_APPLY]);
                            let cancel = bounds(window, app.controls[CAPTURE_CANCEL]);
                            assert_eq!((start.left, start.right), (cancel.left, apply.right));
                            assert!(start.top > apply.bottom);
                            assert_eq!(start.bottom - start.top, apply.bottom - apply.top);
                            assert_eq!(start.bottom - start.top, cancel.bottom - cancel.top);
                        }
                        if dpi == 96 && lang == Language::Hans {
                            render(app, width, height, &format!("sources-{name}-{w}"));
                        }
                    }
                }
            }
        }
        assert!(issues.is_empty(), "{}", issues.into_iter().collect::<Vec<_>>().join("\n"));
    });
}
