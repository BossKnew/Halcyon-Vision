use super::*;

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn white_balance_switch_blends_enabled_modes_and_finishes_on_a_still() {
    use crate::video::{BufferPool, PixelFormat, Rate};
    use WhiteBalance::{GrayEdge, Off, ShadesOfGray, Smart};
    let format = VideoFormat {
        width: 256,
        height: 128,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Rgb32,
        full_range: true,
        transfer: Default::default(),
    };
    let mut pixels = BufferPool::default().buffer(0);
    for y in 0..format.height {
        for x in 0..format.width {
            // Bright, nearly neutral panels and sharply textured green
            // shadows give the two estimators distinct white points.
            let pixel = if y < 48 {
                let v = (165 + x / 12) as u8;
                [v - 26, v, v, 255]
            } else {
                let v = (40 + (17 * x + 23 * y) % 90) as u8;
                [v - v / 5, v, v - v / 4, 255]
            };
            pixels.bytes.extend(pixel);
        }
    }
    let pixels = Arc::new(pixels);
    let frame = |sequence| CaptureFrame {
        file_release: None,
        format,
        sequence,
        pts: format.rate.time(sequence),
        arrival: Instant::now(),
        copy_time: Duration::ZERO,
        pixels: pixels.clone(),
    };
    let gpu = Gpu::new(HWND::default()).unwrap();
    let cfg =
        Settings { generation_enabled: false, white_balance: GrayEdge, dedup: DedupMode::Auto, ..Settings::default() };
    let mut engine = Engine::new(gpu, cfg, Instant::now(), None, true, true);
    let step = |e: &mut Engine, seq| {
        e.accept(frame(seq), None, InputSample::Original).unwrap();
        e.slots.clear();
        let texture = &e.latest_frame.as_ref().unwrap().texture;
        e.gpu.read_sdr_row(texture, format.width)[20].to_le_bytes()[0]
    };
    let edge = step(&mut engine, 0);
    engine.configure(Settings { white_balance: ShadesOfGray, ..cfg });
    let first = step(&mut engine, 1);
    assert!(first.abs_diff(edge) <= 4, "abrupt switch: {edge} -> {first}");
    let mut last = first;
    for seq in 2..=120 {
        let now = step(&mut engine, seq);
        assert!(now.abs_diff(last) <= 5, "step {seq}: {last} -> {now}");
        last = now;
    }
    assert!(last.abs_diff(edge) >= 15, "transition stalled: {edge} -> {last}");
    assert_eq!(engine.metrics.value.unique, 2);
    assert!(engine.balance_switch.is_none());
    engine.configure(cfg);
    assert!(step(&mut engine, 121).abs_diff(last) <= 4);
    engine.configure(Settings { white_balance: Smart, ..cfg });
    let adaptive = step(&mut engine, 122);
    assert!(adaptive.abs_diff(last) <= 8);
    let first_smart = engine.gpu.upload_times(false).find(|u| u.sequence == 122).unwrap();
    assert_eq!(first_smart.tint[3], 0., "stale Adaptive grid");
    engine.configure(Settings { white_balance: Off, ..cfg });
    assert_eq!(step(&mut engine, 123), 166);
    engine.configure(cfg);
    assert_eq!(step(&mut engine, 124), edge, "old gain reused after Off");
    engine.configure(Settings { white_balance: ShadesOfGray, ..cfg });
    engine.restart_timeline();
    assert!(step(&mut engine, 0).abs_diff(last) <= 1, "old gain reused after seek");
}

#[test]
#[ignore = "Read-only query of the current primary monitor and driver profile"]
fn query_primary_display_sync() {
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint},
    };
    let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    assert!(!monitor.0.is_null());
    eprintln!("Primary display VRR: {:?}", Gpu::vrr_status(monitor.0 as usize));
}

#[test]
fn xess_rejects_unsupported_counts_and_only_rebuilds_on_provider_mode_changes() {
    assert!(xess_supported(4, 4));
    assert!(xess_supported(3, 4));
    assert!(!xess_supported(4, 2));
    let xe = Settings { backend: Backend::Xess, ..Settings::simulation() };
    let three = Settings { xess_multiplier: 3, ..xe };
    let four = Settings { xess_multiplier: 4, ..xe };
    assert!(requires_backend_reload(xe, three));
    assert!(!requires_backend_reload(three, four));
    assert!(requires_backend_reload(four, xe));
}

#[test]
fn memc_only_rebuilds_when_the_search_size_changes() {
    let perf = Settings { backend: Backend::Memc, ..Settings::simulation() };
    let standard = Settings { memc_preset: crate::settings::MemcPreset::Standard, ..perf };
    assert!(requires_backend_reload(perf, standard));
    assert!(!requires_backend_reload(perf, Settings { quality: 2, multiplier: 4, ..perf }));
    assert!(!requires_backend_reload(
        Settings { generation_enabled: false, ..perf },
        Settings { generation_enabled: false, ..standard }
    ));
}

#[test]
fn adapter_failure_skips_duplicate_ids_and_stops_on_first_success() {
    let mut attempts = Vec::new();
    let selected = open_adapter(
        7,
        |id| {
            attempts.push(id);
            if id == 9 { Ok(id) } else { Err(format!("adapter {id}")) }
        },
        || vec![0, 7, 8, 8, 9, 10],
    );
    assert_eq!(attempts, [7, 8, 9]);
    assert_eq!(selected, Ok(9));
    assert_eq!(open_adapter::<u64>(7, |id| Err(id.to_string()), || vec![8]), Err("7".into()));
    assert_eq!(open_adapter(3, Ok, || panic!("a working device must stay selected")), Ok(3));
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn unavailable_adapter_rebinds_decoder_and_cancels_pending_handshake() {
    for adopt in [true, false] {
        let feed = Arc::new(Feed::for_file(None));
        let mut worker = Worker::start(
            HWND::default(),
            feed.clone(),
            None,
            WorkerConfig {
                adapter: u64::MAX,
                settings: Settings::default(),
                process_start: Instant::now(),
                simulated: true,
                display_hz: None,
            },
        );
        let device = feed.decoder_device(Duration::from_secs(10)).unwrap();
        assert!(device.is_some());
        let started = Instant::now();
        loop {
            let snapshot = worker.stats.lock().unwrap().clone();
            if snapshot.adapter_fallback {
                assert!(crate::gpu::adapters().iter().any(|a| a.luid == snapshot.adapter_id));
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(5), "missing fallback status");
            thread::sleep(Duration::from_millis(1));
        }
        if adopt {
            worker.adopt_adapter(Settings::default());
        }
        drop(worker);
    }
}

#[test]
fn late_high_file_work_cannot_starve_the_next_midpoint() {
    let now = Instant::now();
    let tick = Duration::from_micros(8333);
    let due = now + tick * 5 / 2;
    assert!(!late_file_midpoint(now, due, tick, tick * 10, PRESENT_LEAD));
    assert!(!late_file_midpoint(now + tick * 2, due, tick, tick, PRESENT_LEAD));
    assert!(late_file_midpoint(now + tick * 2, due, tick, tick * 2, PRESENT_LEAD));
}

#[test]
fn two_refresh_pairs_only_bridge_brief_interruptions_in_confirmed_display_phase() {
    let start = Instant::now();
    let tick = Duration::from_micros(8333);
    let mut clock = LivePairClock::default();
    assert!(clock.recent_pair_grid(start, None).is_none());
    let grid = RefreshGrid { anchor: start, period: tick, index: 100 };
    assert_eq!(clock.recent_pair_grid(start, Some(grid)).unwrap().index, 100);
    for i in [4, 8, 12] {
        assert_eq!(clock.recent_pair_grid(start + tick * i, None).unwrap().anchor, start);
    }
    assert!(clock.recent_pair_grid(start + tick * 13, None).is_none());
    let next = RefreshGrid { anchor: start + tick * 14, index: 114, ..grid };
    assert_eq!(clock.recent_pair_grid(next.anchor, Some(next)).unwrap().index, 114);
}

#[test]
fn fixed_release_preserves_spacing_and_only_advances_late_deadlines() {
    let anchor = Instant::now();
    for hz in [60.0, 60_000.0 / 1001.0, 120.0, 240.0, 240_000.0 / 1001.0] {
        let period = Duration::from_secs_f64(1.0 / hz);
        let grid = RefreshGrid { anchor, period, index: u32::MAX - 1 };
        for us in (0..period.as_micros() as u64).step_by(100) {
            let due = anchor + period + Duration::from_micros(us);
            let release = fixed_release(grid, due, PRESENT_LEAD);
            assert!(release <= due && due - release <= PRESENT_LEAD);
            assert_eq!(fixed_release(grid, due + period, PRESENT_LEAD) - release, period);
            if grid.time(grid.next(due)) - due >= PRESENT_LEAD {
                assert_eq!(release, due);
            }
        }
    }
}

#[test]
fn queue_and_actual_wake_cost_limit_pair_phase() {
    let tick = Duration::from_millis(8);
    let mut clock = LivePairClock::default();
    for _ in 0..12 {
        clock.observe(tick * 4);
    }
    let m = adapt::DisplayCost::default().margins(tick);
    for _ in 0..48 {
        clock.phase(tick, tick * 2, m, Duration::ZERO);
    }
    let free = clock.phase.unwrap();
    assert!(clock.phase(tick, tick * 2, m, tick) < free);
    assert!(clock.grid_phase(tick, tick, m, tick) <= tick * 7 / 4);
}

fn example_costs() -> adapt::Margins {
    adapt::Margins { lead: PRESENT_LEAD, retry: BUSY_RETRY, post: AFTER_VBLANK, cutoff: LOCK_CUTOFF_LEAD }
}

#[test]
fn sampled_pairs_reclaim_only_measured_display_slack_after_gpu_work() {
    let ms = Duration::from_millis;
    let mut clock = LivePairClock::default();
    assert_eq!(clock.sampled_grid_credit(ms(8), ms(1)), Duration::ZERO);
    clock.phase = Some(ms(3));
    assert_eq!(clock.sampled_grid_credit(ms(8), ms(1)), Duration::ZERO);
    clock.display_credit = ms(2);
    assert_eq!(clock.sampled_grid_credit(ms(8), ms(1)), ms(2));
    clock.display_credit = ms(7);
    assert_eq!(clock.sampled_grid_credit(ms(8), ms(1)), ms(4));
    clock.observe(ms(6));
    assert_eq!(clock.sampled_grid_credit(ms(8), ms(1)), ms(1));
    clock.observe(ms(8));
    assert_eq!(clock.sampled_grid_credit(ms(8), ms(1)), Duration::ZERO);
}

#[test]
fn live_double_tracks_a_cost_step_without_extending_the_queue() {
    let tick = Duration::from_millis(8);
    let interval = 2 * tick;
    let mut clock = LivePairClock::default();
    for _ in 0..32 {
        clock.observe(Duration::from_millis(18));
        clock.grid_phase(interval, tick, example_costs(), Duration::ZERO);
    }
    let fast = clock.grid_phase(interval, tick, example_costs(), Duration::ZERO);
    assert_eq!(fast, Duration::from_millis(18) + BUSY_RETRY);
    clock.observe(Duration::from_millis(35));
    let slow = clock.grid_phase(interval, tick, example_costs(), Duration::ZERO);
    assert!(slow >= fast + tick && slow <= fast + 2 * tick);
    for _ in 0..50 {
        clock.observe(Duration::from_millis(80));
        let phase = clock.grid_phase(interval, tick, example_costs(), Duration::ZERO);
        assert!(phase <= 2 * interval + 3 * tick / 4);
    }
    for _ in 0..90 {
        clock.observe(Duration::from_millis(18));
        let previous = clock.phase.unwrap();
        assert!(clock.grid_phase(interval, tick, example_costs(), Duration::ZERO) >= previous - interval / 32);
    }
    assert_eq!(clock.grid_phase(interval, tick, example_costs(), Duration::ZERO), fast);
    let anchor = Instant::now();
    let grid = RefreshGrid { anchor, period: tick, index: u32::MAX - 3 };
    for n in 1..6 {
        let submitted = anchor + tick * n - tick / 2;
        assert_eq!(follow_midpoint(grid, anchor, submitted, interval, LOCK_CUTOFF_LEAD), submitted + interval);
    }
    assert!(follow_midpoint(grid, anchor, anchor + 10 * tick, interval, LOCK_CUTOFF_LEAD) < anchor + interval * 4);
}

#[test]
fn fixed_120_uses_whole_refreshes_only_for_matching_output_rates() {
    use crate::video::Rate;
    for hz in [120.0, 120_000.0 / 1001.0] {
        for capture in [Rate::FPS_60.period(), Rate::FPS_5994.period()] {
            for jitter in [Duration::ZERO, Duration::from_micros(900)] {
                for measured in [capture * 2 + jitter, capture * 2 - jitter] {
                    let pair = half_rate_period(measured, capture);
                    assert_eq!(vfg_sync_interval(pair / 2, hz), 2);
                }
            }
            assert_eq!(half_rate_period(capture * 3, capture), capture * 3);
            assert_eq!(vfg_sync_interval(capture / 2, hz), 1);
            assert_eq!(vfg_sync_interval(capture * 2 / 3, hz), 1);
            assert_eq!(vfg_sync_interval(capture * 3 / 2, hz), 3);
            assert_eq!(vfg_sync_interval(capture * 2, hz), 4);
        }
        for fps in [24.0, 48.0, 50.0, 72.0, 90.0, 120.0] {
            assert_eq!(vfg_sync_interval(Duration::from_secs_f64(1.0 / fps), hz), 1);
        }
    }
    assert_eq!(vfg_sync_interval(Rate::FPS_60.period(), 60.0), 1);
    assert_eq!(vfg_sync_interval(Rate::FPS_60.period(), 144.0), 1);
}

#[test]
fn quad_at_refresh_keeps_four_slots_through_capture_jitter() {
    use crate::video::Rate;
    let start = Instant::now();
    for rate in [Rate::FPS_60, Rate::FPS_5994] {
        let mut clock = LivePairClock::default();
        let period = rate.time(2);
        let step = period / 4;
        let mut previous: Option<Instant> = None;
        for i in 0..1200 {
            let pts = rate.time(i * 2);
            // Alternate early and late callbacks, including an isolated
            // delay longer than one output frame on the capture thread.
            let jitter = if i == 200 {
                step * 5 / 4
            } else if i % 2 == 0 {
                step / 4
            } else {
                Duration::ZERO
            };
            let time = OutputTime { pts, arrival: start + pts + jitter };
            let times = clock.quad_deadlines(time, period);
            for pair in times.windows(2) {
                assert!((pair[1] - pair[0]).abs_diff(step) <= Duration::from_nanos(1));
            }
            if let Some(last) = previous {
                assert!((times[3] - last).abs_diff(period) <= period / 128);
            }
            // Do not accumulate any queue delay over the 1000/1001 clock.
            assert!(times[3] > start + pts + period && times[3] < start + pts + period + step);
            previous = Some(times[3]);
        }
        let restart = start + Duration::from_secs(90);
        let times = clock.quad_deadlines(OutputTime { pts: Duration::ZERO, arrival: restart }, period);
        assert_eq!(times[3], restart + period + period / 8);
    }
}

#[test]
fn live_double_keeps_midpoint_and_original_two_refreshes_apart() {
    let start = Instant::now();
    let tick = Duration::from_nanos(8_333_333);
    let grid = RefreshGrid { anchor: start, period: tick, index: u32::MAX - 10 };
    assert!(!pair_grid(tick * 2, grid));
    assert!(!pair_grid(tick * 3, grid));
    assert!(!pair_grid(tick * 5, grid));
    assert!(!pair_grid(tick * 9 / 2, grid));
    assert!(pair_grid(tick * 4, grid));
    assert!(pair_grid(crate::video::Rate::FPS_5994.time(2), grid));
    let mut last = None;
    for i in 0..150 {
        let offset = tick * (4 * i);
        let grid = RefreshGrid { anchor: start + offset, index: grid.index.wrapping_add(4 * i), ..grid };
        let first = grid.anchor + tick * 5 / 2 + if i % 2 == 0 { tick / 12 } else { Duration::ZERO };
        let pair = burst_deadlines(first, tick * 4, 2, last, Some(grid));
        assert_eq!(pair[1] - pair[0], tick * 2);
        if let Some(prev) = last {
            assert_eq!(pair[0] - prev, tick * 2);
        }
        last = Some(pair[1]);
    }
}

#[test]
fn fixed_phase_spacing_tracks_the_display_ratio() {
    for hz in [100., 120., 144., 165., 180., 200., 240., 360.] {
        let tick = Duration::from_secs_f64(1. / hz);
        for n in 2..=4 {
            assert_eq!(vfg_sync_interval(tick * n, hz), n);
        }
        assert_eq!(vfg_sync_interval(tick * 4 / 3, hz), 1);
        let first = Instant::now();
        let times = quarter_deadlines(first, tick * 4, None, None);
        assert_eq!(times[1] - times[0], tick);
        assert_eq!(times[2] - times[1], tick);
        let next = quarter_deadlines(first + tick * 4 + tick / 4, tick * 4, Some(times[2]), None);
        assert_eq!(next[0] - times[2], tick * 2);
    }
}

#[test]
fn fixed_240_schedules_each_picture_for_its_display_time() {
    use crate::video::Rate;
    for hz in [239.989, 240.0, 240_000.0 / 1001.0] {
        for rate in [Rate::FPS_60, Rate::FPS_5994] {
            let pair = rate.period() * 2;
            assert_eq!(vfg_sync_interval(pair / 2, hz), 4);
            assert_eq!(vfg_sync_interval(pair / 3, hz), 1);
            assert_eq!(vfg_sync_interval(pair / 4, hz), 2);
            assert_eq!(vfg_sync_interval(rate.period() / 4, hz), 1);
        }
    }
    let holds = [0, 1, 2].map(triple_interval);
    assert_eq!(holds, [2, 3, 3]);
    assert_eq!(holds.iter().sum::<u32>(), 8);
    let mut tick = holds[2];
    for (i, t) in THREE_ON_EIGHT.into_iter().enumerate() {
        assert_eq!(tick, t);
        tick += holds[i];
    }
}

#[test]
fn live_bursts_keep_three_and_four_outputs_on_a_240_hz_display() {
    use crate::video::Rate;
    let period = Rate::FPS_60.time(2);
    assert!(!fits_live_burst(2, period, 240.0));
    assert!(!fits_live_burst(3, period, 120.0));
    assert!(!fits_live_burst(4, Rate::FPS_60.period(), 240.0));
    for multiplier in [3, 4] {
        for hz in [240.0, 240_000.0 / 1001.0] {
            assert!(fits_live_burst(multiplier, period, hz));
            let tick = Duration::from_secs_f64(1.0 / hz);
            let start = Instant::now();
            let mut previous = None;
            for pair in 0..128 {
                let anchor = start + tick * (8 * pair);
                let grid = RefreshGrid { anchor, period: tick, index: (u32::MAX - 4).wrapping_add(pair * 8) };
                // Straddle a rounding boundary without changing the capture cadence.
                let boundary = anchor + tick * 8 - tick * 8 * (multiplier - 1) / multiplier - tick / 2;
                let first = if pair % 2 == 0 { boundary - tick / 16 } else { boundary + tick / 16 };
                let times = burst_deadlines(first, tick * 8, multiplier, previous, Some(grid));
                for (i, &due) in times[..multiplier as usize].iter().enumerate() {
                    let ticks = if multiplier == 4 { 2 } else { [3, 2, 3][i] };
                    if let Some(last) = previous {
                        assert_eq!(due - last, tick * ticks);
                    }
                    assert_eq!(grid.time(grid.next(due)) - due, tick / 2);
                    previous = Some(due);
                }
            }
        }
    }
}

#[test]
fn late_first_interpolation_cannot_compress_the_middle_to_one_refresh() {
    let start = Instant::now();
    let tick = Duration::from_millis(4);
    let due = start + tick * 4 + tick / 8;
    assert_eq!(triple_middle_release(due, tick, None), due);
    for time in [2, 3, 4, 5] {
        let observed = Some((start + tick * time, tick * time));
        let release = triple_middle_release(due, tick, observed);
        assert_eq!(release, if time == 4 { due + tick } else { due });
    }
    assert_eq!(triple_middle_release(due + tick, tick, Some((start + tick * 4, tick * 4))), due + tick);
}

#[test]
fn fixed_burst_keeps_motion_spacing_and_uses_drift_for_the_first_phase() {
    let start = Instant::now();
    let tick = Duration::from_millis(4);
    let triple = fixed_burst(start, tick * 8, 3, None, None);
    assert_eq!(triple[1] - triple[0], tick * 2);
    assert_eq!(triple[2] - triple[1], tick * 3);
    let grid = RefreshGrid { anchor: start, period: tick, index: 23 };
    let last = start + tick / 2;
    let quad = fixed_burst(start + tick * 3, tick * 8, 4, Some(last), Some(grid));
    assert_eq!(quad[0] - last, tick * 3);
    for w in quad.windows(2) {
        assert_eq!(w[1] - w[0], tick * 2);
    }
}

#[test]
fn live_bursts_follow_5994_drift_and_fall_back_to_the_source_clock() {
    use crate::video::Rate;
    let start = Instant::now();
    let tick = Duration::from_secs_f64(1.0 / 240.0);
    let period = Rate::FPS_5994.time(2);
    for multiplier in [3, 4] {
        let mut previous = None;
        let mut total = Duration::ZERO;
        for pair in 0..=625 {
            let anchor = start + period * pair;
            let index = ((anchor - start).as_nanos() / tick.as_nanos()) as u32;
            let grid = RefreshGrid { anchor: start + tick * index, period: tick, index };
            let first = anchor + Duration::from_millis(7);
            let times = burst_deadlines(first, period, multiplier, previous, Some(grid));
            let ideal = first + period * (multiplier - 1) / multiplier + tick / 2;
            let end = times[multiplier as usize - 1];
            assert!(end.max(ideal) - end.min(ideal) <= tick * 3 / 4);
            for &due in &times[..multiplier as usize] {
                if let Some(last) = previous {
                    assert!(due - last == tick * 2 || due - last == tick * 3);
                    if pair > 125 {
                        total += due - last;
                    }
                }
                previous = Some(due);
            }
        }
        // After the first phase correction, 500 pairs span four extra refreshes.
        assert_eq!(total, tick * 4004);
        let times = burst_deadlines(start, period, multiplier, previous, None);
        for i in 0..multiplier {
            assert_eq!(times[i as usize], start + period * i / multiplier);
        }
    }
}

#[test]
fn vsync_fits_interpolation_to_each_pair_in_mixed_cadence() {
    use crate::video::Rate;
    for rate in [Rate::FPS_60, Rate::FPS_5994] {
        let capture = rate.period();
        for refresh in [60.0, 60_000.0 / 1001.0] {
            for fps in [30_u64, 32, 40, 60] {
                let mut last = 0;
                let mut displayed = 0;
                for n in 1..=fps {
                    let next = (n * 60).div_ceil(fps);
                    let gap = rate.time(next) - rate.time(last);
                    let ticks = vsync_pair_ticks(gap, capture, refresh).unwrap();
                    assert_eq!(u64::from(ticks), next - last);
                    displayed += ticks;
                    last = next;
                }
                assert_eq!(displayed, 60);
            }
            assert_eq!(vsync_pair_ticks(capture * 2 - Duration::from_millis(1), capture, refresh), Some(2));
            assert_eq!(vsync_pair_ticks(capture + capture / 2, capture, refresh), None);
            assert_eq!(vsync_pair_ticks(capture * 3, capture, refresh), None);
        }
        assert_eq!(vsync_pair_ticks(capture, capture, 120.0), None);
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn vfg_missing_runtime_reports_load_failure_once() {
    use crate::video::{PixelFormat, Rate};
    let format = VideoFormat {
        width: 960,
        height: 540,
        rate: Rate::FPS_60,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    let settings = Settings {
        backend: Backend::Vfg,
        generation_enabled: true,
        multiplier: 4,
        quality: 1,
        vfg_performance: true,
        ..Default::default()
    };
    let gpu = Gpu::new(HWND::default()).unwrap();
    gpu.set_format(format).unwrap();
    let mut engine = Engine::new(gpu, settings, Instant::now(), None, true, true);
    engine.format = Some(format);
    engine.metrics.value.first_frame_ms = Some(1.0);
    engine.select_vfg_indexing(4);
    let missing = crate::storage::root().join("vfg-test-unavailable/nvidia-vfg");
    let model = VfgModel { hdr: false, size: [format.width, format.height], quality: 1 };
    let load = engine.gpu.load_vfg(&missing, model.size, model.quality, model.hdr, true);
    engine.load = Some((model, load));
    engine.attempted = true;
    let start = Instant::now();
    loop {
        engine.select_vfg_indexing(4);
        engine.load_backend();
        if engine.load.is_none() {
            assert!(engine.pair.is_none() && engine.attempted && !engine.metrics.value.backend_error.is_empty());
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "VFG load failure was not reported");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter and the staged NVIDIA VFG runtime"]
fn live_vfg_keeps_pending_frames_across_deduplicated_pairs() {
    use crate::video::{BufferPool, PixelFormat, Rate};
    let format = VideoFormat {
        width: 960,
        height: 540,
        rate: Rate::FPS_5994,
        pixel: PixelFormat::Nv12,
        full_range: false,
        transfer: Default::default(),
    };
    let tick = format.rate.period();
    let gpu = Gpu::new(HWND::default()).unwrap();
    gpu.set_format(format).unwrap();
    let mut engine = Engine::new(gpu, Settings::simulation(), Instant::now(), None, true, true);
    engine.format = Some(format);
    engine.metrics.value.simulated_display_hz = Some(60.0);
    let runtime = crate::gpu::vfg_output_test::runtime_dir();
    let mut load = engine.gpu.load_vfg(&runtime, [format.width, format.height], 1, false, false);
    let started = Instant::now();
    engine.pair = Some(PairGenerator::Vfg(Box::new(loop {
        if let Some(result) = load.poll() {
            break result.unwrap();
        }
        assert!(started.elapsed() < Duration::from_secs(20), "VFG model load timed out");
        thread::sleep(Duration::from_millis(5));
    })));

    let pool = BufferPool::default();
    let frame = |sequence, luma, age| {
        let mut pixels = pool.buffer(format.byte_len());
        pixels.bytes.fill(luma);
        CaptureFrame {
            file_release: None,
            format,
            sequence,
            pts: format.rate.time(sequence),
            arrival: Instant::now() - age,
            copy_time: Duration::ZERO,
            pixels: Arc::new(pixels),
        }
    };
    let queued = |engine: &Engine| {
        engine
            .slots
            .iter()
            .map(|slot| (slot.previous.as_ref().map(|prev| prev.sequence), slot.reference.sequence))
            .collect::<Vec<_>>()
    };
    {
        engine.configure(Settings { display_sync: DisplaySync::Vsync, ..engine.settings });
        engine.reset_timing();
        engine.accept(frame(0, 32, tick * 3), None, InputSample::Original).unwrap();
        engine.slots.pop_front();
        engine.accept(frame(2, 36, tick * 2), None, InputSample::Original).unwrap();
        engine.slots[0].update_generation(engine.pair.as_ref().unwrap(), Instant::now()).unwrap();
        engine.slots[1].due = Instant::now() + tick;
        engine.accept(frame(4, 40, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(Some(0), 2), (None, 2), (Some(2), 4), (None, 4)]);
        assert!(engine.slots[0].submitted);
        // Reset invalidates the old identities while the discarded GPU job retires.
        engine.reset_timing();
        engine.accept(frame(0, 32, tick * 4), None, InputSample::Original).unwrap();
        engine.slots.pop_front(); // Original 0 has already presented.
        engine.accept(frame(2, 36, tick * 2), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(Some(0), 2), (None, 2)]);
        engine.slots.pop_front(); // The 0–2 midpoint took the last display permit.
        engine.accept(frame(3, 36, tick), None, InputSample::Original).unwrap();
        engine.accept(frame(4, 40, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(None, 2), (Some(2), 4), (None, 4)]);
        assert_eq!(engine.generation_index(), Some(1));

        // The next capture is adjacent while the 2–4 midpoint is in flight.
        let started = Instant::now();
        while !engine.slots[1].submitted {
            engine.slots[1].update_generation(engine.pair.as_ref().unwrap(), Instant::now()).unwrap();
            assert!(started.elapsed() < Duration::from_secs(3), "New pair blocked after resetting an in-flight job");
            if !engine.slots[1].submitted {
                thread::sleep(Duration::from_millis(1));
            }
        }
        engine.slots.pop_front();
        engine.accept(frame(5, 44, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(Some(2), 4), (None, 4), (Some(4), 5), (None, 5)]);
        assert!(engine.slots[0].submitted);
        let started = Instant::now();
        while engine.slots[0].generated.is_none() {
            engine.slots[0].update_generation(engine.pair.as_ref().unwrap(), Instant::now()).unwrap();
            assert!(started.elapsed() < Duration::from_secs(3), "Retained VFG job did not complete");
            thread::sleep(Duration::from_millis(1));
        }

        engine.slots.pop_front(); // The midpoint presented, leaving two originals.
        engine.accept(frame(7, 48, tick * 4), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(None, 4), (None, 5), (Some(5), 7), (None, 7)]);
        engine.accept(frame(9, 52, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(Some(7), 9), (None, 9)]);
        engine.accept(frame(11, 56, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(None, 9), (Some(9), 11), (None, 11)]);
        engine.accept(frame(12, 60, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(None, 9), (None, 11), (Some(11), 12), (None, 12)]);
        engine.accept(frame(14, 200, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(None, 14)]); // A scene cut invalidates the old pair.
    }

    // The requested 4x at 59.94 Hz cannot fit a 60 Hz output. Every
    // fraction is still scheduled after repeated missed deadlines.
    engine.configure(Settings {
        multiplier: 4,
        display_sync: DisplaySync::Vsync,
        dedup: DedupMode::Off,
        ..engine.settings
    });
    engine.reset_timing();
    for _ in 0..10 {
        engine.competitive_budget.missed();
    }
    engine.accept(frame(0, 32, tick), None, InputSample::Original).unwrap();
    engine.slots.pop_front();
    engine.accept(frame(1, 36, Duration::ZERO), None, InputSample::Original).unwrap();
    assert_eq!(engine.metrics.value.effective_multiplier, 4);
    assert!(engine.metrics.value.target_fps > 239.0);
    assert!(engine.metrics.value.fallbacks.entries().any(|(reason, _)| reason == Reason::Refresh));
    assert_eq!(queued(&engine), [(Some(0), 1), (Some(0), 1), (Some(0), 1), (None, 1)]);

    // A lost display grid must not turn a valid job into original-only output.
    let now = Instant::now();
    for slot in &mut engine.slots {
        slot.lock_to(Some(LockedSlot { index: 1, vblank: now + tick, lead: tick / 4, cutoff: LOCK_CUTOFF_LEAD }));
    }
    engine.fallback_display_lock(now);
    assert_eq!(engine.slots.iter().filter(|s| s.previous.is_some()).count(), 3);
    assert!(engine.slots.iter().all(|s| s.locked.is_none()));

    // A 59.94 Hz transport with duplicate pairs takes eight refreshes per
    // unique picture. Keep the requested multiplier and any pending original
    // even when Boost is off and the next capture arrives early.
    engine.metrics.value.simulated_display_hz = Some(240.0);
    for multiplier in [3, 4] {
        engine.configure(Settings {
            multiplier,
            display_sync: DisplaySync::Vsync,
            dedup: DedupMode::HalfRate,
            ..engine.settings
        });
        engine.reset_timing();
        engine.accept(frame(0, 32, tick * 2), None, InputSample::Original).unwrap();
        engine.slots.pop_front();
        engine.accept(frame(1, 32, tick), None, InputSample::Original).unwrap();
        engine.accept(frame(2, 36, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(engine.metrics.value.effective_multiplier, multiplier);
        assert_eq!(engine.slots.len(), multiplier as usize);
        assert!(engine.paced_pairs() && engine.real_due.is_some());
        assert_eq!(engine.present_mode(), DisplaySync::Vsync);
        assert!(!engine.pair.as_ref().unwrap().indexed());
        while engine.slots.len() > 1 {
            engine.slots.pop_front();
        }
        engine.accept(frame(4, 40, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(engine.slots.len(), multiplier as usize + 1);
        assert_eq!(queued(&engine)[0], (None, 2));
    }

    engine.metrics.value.simulated_display_hz = None;
    // No DXGI feedback yet. G3 took the last permit and the previous
    // original is pending when the new pair arrives. Keep all three phases.
    for boost in [true, false] {
        engine.refresh = 120.0;
        engine.configure(Settings {
            multiplier: 4,
            vfg_performance: boost,
            display_sync: DisplaySync::Vsync,
            dedup: DedupMode::HalfRate,
            ..engine.settings
        });
        engine.reset_timing();
        let start = Instant::now();
        let sample = |seq, luma| {
            let mut f = frame(seq, luma, Duration::ZERO);
            f.arrival = start + f.pts;
            f
        };
        let skipped = engine.metrics.value.skipped;
        for (i, value) in [32, 32, 36, 36, 40].into_iter().enumerate() {
            engine.accept(sample(i as u64, value), None, InputSample::Original).unwrap();
            if i == 0 {
                engine.slots.pop_front();
            } else if i == 2 {
                engine.slots.drain(..3);
            }
        }
        assert!(engine.paced_pairs());
        assert_eq!(queued(&engine), [(None, 2), (Some(2), 4), (Some(2), 4), (Some(2), 4), (None, 4)]);
        assert_eq!(engine.generation_index(), Some(1));
        assert!(engine.slots.iter().all(|s| s.sync_interval == 1));
        assert_eq!([1, 2, 3].map(|i: usize| engine.slots[i].fraction), [0.25, 0.5, 0.75]);
        let end = engine.slots[4].due;
        assert!((end - engine.slots[0].due).abs_diff(tick * 2) <= Duration::from_nanos(1));
        engine.slots.drain(..4);
        engine.accept(sample(5, 40), None, InputSample::Original).unwrap();
        engine.accept(sample(6, 210), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(None, 4), (None, 6)]);
        assert_eq!(engine.slots[1].due, end + tick * 2);
        assert_eq!(engine.metrics.value.skipped, skipped);
    }

    // Exercise the measured-monitor path too. A continuous cut keeps
    // the previous original but never generates across the scene change.
    engine.refresh = 239.989;
    for (multiplier, intervals) in [(2, &[4, 4][..]), (3, &[2, 3, 3][..]), (4, &[2, 2, 2, 2][..])] {
        engine.configure(Settings {
            multiplier,
            display_sync: DisplaySync::Vsync,
            dedup: DedupMode::HalfRate,
            ..engine.settings
        });
        engine.reset_timing();
        engine.accept(frame(0, 32, tick * 4), None, InputSample::Original).unwrap();
        engine.slots.pop_front();
        engine.accept(frame(1, 32, tick * 3), None, InputSample::Original).unwrap();
        engine.accept(frame(2, 36, tick * 2), None, InputSample::Original).unwrap();
        assert_eq!(engine.slots.iter().map(|s| s.sync_interval).collect::<Vec<_>>(), intervals);
        if multiplier == 3 {
            assert_eq!(engine.slots[0].fraction, 3.0 / 8.0);
            assert_eq!(engine.slots[1].fraction, 5.0 / 8.0);
        }
        let last_due = engine.real_due.unwrap();
        while engine.slots.len() > 1 {
            engine.slots.pop_front();
        }
        engine.accept(frame(3, 36, tick), None, InputSample::Original).unwrap();
        engine.accept(frame(4, 210, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(None, 2), (None, 4)]);
        assert_eq!(engine.slots[1].due, last_due + tick * 2);
        if multiplier == 2 {
            assert_eq!(engine.slots[1].grid_interval, Some(tick));
        }
    }

    // Exercise the measured 120 Hz clock with a 59.94 Hz source. Release
    // both pictures against the same grid, including an overlapping pair.
    engine.configure(Settings {
        multiplier: 2,
        dedup: DedupMode::HalfRate,
        display_sync: DisplaySync::Vsync,
        ..engine.settings
    });
    engine.reset_timing();
    engine.refresh = 120.0;
    engine.metrics.value.driver_vrr = None;
    engine.driver_refresh = Default::default();
    engine.accept(frame(0, 32, tick * 2), None, InputSample::Original).unwrap();
    engine.slots.pop_front();
    engine.accept(frame(1, 32, tick), None, InputSample::Original).unwrap();
    let step = Duration::from_micros(8333);
    let start = Instant::now() - step * 5;
    for index in 1..=5 {
        let qpc = 8333 * u64::from(index);
        let sample = ScanoutSample {
            sync_qpc: qpc,
            observed_qpc: qpc,
            sync_refresh: index,
            present_refresh: index,
            ..ScanoutSample::default()
        };
        engine.metrics.scanout(sample, start + step * index, qpc, 1_000_000, engine.refresh, false);
    }
    engine.pair_clock.observe(Duration::from_millis(13));
    engine.accept(frame(2, 36, Duration::ZERO), None, InputSample::Original).unwrap();
    assert_eq!(queued(&engine), [(Some(0), 2), (None, 2)]);
    assert!(engine.slots.iter().all(|s| s.paced_tick() == Some(step) && s.waits_for_receipt(2)));
    assert_eq!(engine.slots[0].fraction, 0.5);
    assert_eq!(engine.slots[1].due - engine.slots[0].due, 2 * step);
    engine.slots.pop_front();
    let mut next = frame(4, 40, Duration::ZERO);
    next.arrival = engine.slots[0].reference.clock.arrival + tick * 2;
    engine.accept(next, None, InputSample::Original).unwrap();
    assert_eq!(queued(&engine), [(None, 2), (Some(2), 4), (None, 4)]);
    assert!(engine.slots.iter().all(|s| s.sync_interval == 2));

    // Supply measured-clock samples for a non-divisor and exercise the
    // actual slot construction, including non-uniform VFG timesteps.
    engine.metrics.value.tearing_supported = true;
    for (hz, mode, gap, intervals, fractions) in
        [(144., DedupMode::HalfRate, 2, [1, 2, 1], [0.4, 0.6]), (240., DedupMode::Off, 1, [2, 1, 1], [0.25, 0.75])]
    {
        engine.configure(Settings { multiplier: 3, display_sync: DisplaySync::Vsync, dedup: mode, ..engine.settings });
        engine.reset_timing();
        engine.metrics.value.driver_vrr = None;
        engine.driver_refresh = Default::default();
        engine.refresh = hz;
        engine.accept(frame(0, 32, tick * gap), None, InputSample::Original).unwrap();
        engine.slots.pop_front();
        if gap == 2 {
            engine.accept(frame(1, 32, tick), None, InputSample::Original).unwrap();
        }
        let step = (1_000_000.0 / hz).round() as u64;
        let start = Instant::now() - Duration::from_micros(step * 5);
        for index in 1..=5 {
            let qpc = step * u64::from(index);
            let sample = ScanoutSample {
                sync_qpc: qpc,
                observed_qpc: qpc,
                sync_refresh: index,
                present_refresh: index,
                ..ScanoutSample::default()
            };
            engine.metrics.scanout(sample, start + Duration::from_micros(qpc), qpc, 1_000_000, hz, false);
        }
        engine.accept(frame(u64::from(gap), 36, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(engine.slots.iter().map(|s| s.sync_interval).collect::<Vec<_>>(), intervals);
        assert_eq!([engine.slots[0].fraction, engine.slots[1].fraction], fractions);
        assert!(engine.slots.iter().all(|s| s.exact_timestep && s.source_paced));
    }
    engine.metrics.value.driver_vrr = None;

    // The fullscreen hint can disappear long before the driver starts
    // variable refresh. Keep generation and release on the source clock
    // even if the next driver poll briefly reports inactive.
    for (sync, hz) in [(DisplaySync::Vrr, 120.), (DisplaySync::Vsync, 240.)] {
        engine.refresh = hz;
        engine.configure(Settings { multiplier: 2, display_sync: sync, dedup: DedupMode::HalfRate, ..engine.settings });
        engine.reset_timing();
        engine.driver_refresh = Default::default();
        let start = Instant::now() - tick * 2;
        let sample = |sequence, luma| {
            let mut f = frame(sequence, luma, Duration::ZERO);
            f.arrival = start + f.pts;
            f
        };
        engine.accept(sample(0, 32), None, InputSample::Original).unwrap();
        engine.slots.pop_front();
        engine.accept(sample(1, 32), None, InputSample::Original).unwrap();
        engine.driver_refresh.observe(Some(true), false);
        engine.driver_refresh.observe(Some(false), true);
        engine.accept(sample(2, 36), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(Some(0), 2), (None, 2)]);
        assert!(engine.slots.iter().all(|s| s.source_paced && s.sync_interval == 1));
        assert_eq!(engine.slots[0].fraction, 0.5);
        assert_eq!(engine.slots[1].due - engine.slots[0].due, tick);
        engine.pair_clock.display_credit = tick;
        assert!(engine.slots.iter().all(|slot| engine.output_due(slot) == slot.due));

        // One held interval at a cut. Do not discard the preceding
        // original or mix the two scenes in a midpoint.
        let last_due = engine.slots[1].due;
        engine.slots.pop_front();
        engine.accept(sample(3, 36), None, InputSample::Original).unwrap();
        engine.accept(sample(4, 210), None, InputSample::Original).unwrap();
        assert_eq!(queued(&engine), [(None, 2), (None, 2), (None, 4)]);
        assert!(engine.slots[1].redraw);
        assert_eq!(engine.output_due(&engine.slots[1]), last_due + tick);
        assert_eq!(engine.output_due(&engine.slots[2]), last_due + tick * 2);

        // Late input must not move the next original beyond the
        // nominal pair just to recover a missed midpoint deadline.
        engine.reset_timing();
        engine.driver_refresh.observe(Some(true), false);
        engine.accept(frame(0, 32, tick * 4), None, InputSample::Original).unwrap();
        engine.slots.pop_front();
        engine.accept(frame(1, 32, tick * 3), None, InputSample::Original).unwrap();
        let now = Instant::now();
        engine.accept(frame(2, 36, tick * 2), None, InputSample::Original).unwrap();
        assert!(engine.slots[0].due >= now);
        assert!(engine.slots[1].due - engine.slots[0].due <= tick);
    }

    // Neither the refresh rate nor the application sync selector alone
    // determines the display clock. Check non-divisors, the mode ceiling
    // and the path back to fixed refresh with the same VFG instance.
    for sync in [DisplaySync::Vsync, DisplaySync::Vrr] {
        for hz in [60., 75., 100., 119.88, 120., 144., 165., 240.] {
            for multiplier in 2..=4 {
                engine.configure(Settings {
                    multiplier,
                    display_sync: sync,
                    dedup: DedupMode::HalfRate,
                    ..engine.settings
                });
                engine.reset_timing();
                engine.refresh = hz;
                engine.driver_refresh = Default::default();
                engine.driver_refresh.observe(Some(sync != DisplaySync::Vrr), false);
                let period = format.rate.time(2);
                let fits = hz + 0.001 >= format.rate.fps() * f64::from(multiplier) / 2.;
                let ticks = vfg_sync_interval(tick, hz);
                let content_clock = sync == DisplaySync::Vrr || ticks == 4;
                assert_eq!(engine.variable_vfg(period, hz), content_clock || (ticks == 2 && multiplier == 3));
                engine.accept(frame(0, 32, tick * 2), None, InputSample::Original).unwrap();
                engine.slots.pop_front();
                engine.accept(frame(1, 32, tick), None, InputSample::Original).unwrap();
                engine.accept(frame(2, 36, Duration::ZERO), None, InputSample::Original).unwrap();
                assert_eq!(engine.slots.len(), multiplier as usize);
                if content_clock {
                    for (i, slot) in engine.slots.iter().enumerate() {
                        assert!(slot.source_paced && slot.sync_interval == 1);
                        assert_eq!(engine.present_mode(), sync);
                        assert_eq!(slot.due - engine.slots[0].due, period * i as u32 / multiplier);
                        if slot.previous.is_some() {
                            assert_eq!(slot.fraction, (i + 1) as f32 / multiplier as f32);
                        }
                    }
                    for _ in 0..3 {
                        engine.driver_refresh.observe(Some(false), true);
                    }
                    assert_eq!(engine.variable_vfg(period, hz), sync == DisplaySync::Vrr);
                    assert_eq!(engine.present_mode(), sync);
                } else if sync == DisplaySync::Vsync && hz == 120.0 && multiplier == 2 {
                    assert!(engine.slots.iter().all(|s| !s.source_paced && s.sync_interval == 1));
                }
                if !fits {
                    assert!(engine.metrics.value.fallbacks.entries().any(|(reason, _)| reason == Reason::Refresh));
                }
            }
        }
    }
    // The fullscreen G-SYNC preference alone must not opt into tearing.
    // With no active driver override, retain the 240 Hz eight-refresh plan.
    for (multiplier, holds, fractions) in [(2, &[4, 4][..], &[0.5][..]), (3, &[2, 3, 3][..], &[0.375, 0.625][..])] {
        engine.configure(Settings {
            multiplier,
            display_sync: DisplaySync::Vsync,
            dedup: DedupMode::HalfRate,
            ..engine.settings
        });
        engine.reset_timing();
        engine.refresh = 239.989;
        engine.driver_refresh = Default::default();
        engine.metrics.value.driver_vrr = Some(crate::gpu::VrrStatus {
            mode: Some(crate::gpu::VrrMode::Fullscreen),
            supported: Some(true),
            possible: true,
            requested: false,
            active: false,
        });
        engine.accept(frame(0, 32, tick * 2), None, InputSample::Original).unwrap();
        engine.slots.pop_front();
        engine.accept(frame(1, 32, tick), None, InputSample::Original).unwrap();
        engine.accept(frame(2, 36, Duration::ZERO), None, InputSample::Original).unwrap();
        assert_eq!(engine.present_mode(), DisplaySync::Vsync);
        assert_eq!(engine.slots.iter().map(|s| s.sync_interval).collect::<Vec<_>>(), holds);
        assert_eq!(
            engine.slots.iter().filter(|s| s.previous.is_some()).map(|s| s.fraction).collect::<Vec<_>>(),
            fractions
        );
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn fixed_sampler_schedules_40hz_and_retains_one_tick_pixels() {
    use crate::video::{BufferPool, PixelFormat, Rate};
    let pool = BufferPool::default();
    for (rate, mode, stride) in [
        (Rate::FPS_120, DedupMode::ThirdRate, 3),
        (Rate::FPS_11988, DedupMode::ThirdRate, 3),
        (Rate::FPS_60, DedupMode::HalfRate, 2),
    ] {
        let format = VideoFormat {
            width: 320,
            height: 180,
            rate,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Default::default(),
        };
        let gpu = Gpu::new(HWND::default()).unwrap();
        gpu.set_format(format).unwrap();
        let mut engine = Engine::new(
            gpu,
            Settings {
                backend: Backend::Memc,
                generation_enabled: true,
                dedup: mode,
                display_sync: DisplaySync::Vsync,
                ..Settings::simulation()
            },
            Instant::now(),
            None,
            true,
            true,
        );
        engine.format = Some(format);
        engine.refresh = rate.fps();
        engine.pair = Some(PairGenerator::Memc(engine.gpu.load_memc([format.width, format.height]).unwrap()));
        let start = Instant::now();
        let frame = |sequence, marker| {
            let mut pixels = pool.buffer(format.byte_len());
            pixels.bytes.fill(64);
            pixels.bytes[150] = marker;
            CaptureFrame {
                format,
                sequence,
                pts: rate.time(sequence),
                arrival: start + rate.time(sequence),
                file_release: None,
                copy_time: Duration::ZERO,
                pixels: Arc::new(pixels),
            }
        };
        engine.accept(frame(0, 12), None, InputSample::Original).unwrap();
        // Keep the previous original queued past the early opportunity.
        engine.slots.front_mut().unwrap().due = start + Duration::from_secs(1);
        for n in 1..stride {
            engine.accept(frame(n, if n == stride - 1 { 32 } else { 12 }), None, InputSample::Original).unwrap();
        }
        engine.slots.clear();
        engine.accept(frame(stride, 54), None, InputSample::Original).unwrap();
        let accepted = engine.last_sample.as_ref().unwrap();
        assert_eq!(
            (accepted.sequence, accepted.pts, accepted.pixels.bytes[150]),
            (stride - 1, rate.time(stride - 1), 32)
        );
        let real = engine.latest_frame.as_ref().unwrap();
        assert_eq!((real.pts, real.clock.pts), (rate.time(stride - 1), rate.time(stride)));
        assert_eq!(engine.slots.len(), 2);
        if stride == 3 {
            assert_eq!(engine.slots[0].fraction, 2.0 / 3.0);
            assert_eq!((engine.slots[0].sync_interval, engine.slots[1].sync_interval), (1, 2));
        } else {
            // The saved image was captured a tick before the callback that
            // selected it. Its midpoint must still have a full output slot.
            assert_eq!(real.arrival, start + rate.time(1));
            assert_eq!(real.clock.arrival, start + rate.time(2));
            assert!(engine.slots[1].due >= real.clock.arrival + rate.period());
        }
        assert!((engine.metrics.value.target_fps - rate.fps() * 2. / stride as f64).abs() < 0.001);
        for n in stride + 1..=stride * 2 {
            engine.slots.clear();
            engine.accept(frame(n, 54), None, InputSample::Original).unwrap();
        }
        let last = engine.last_sample.as_ref().unwrap();
        assert_eq!((last.sequence, last.pixels.bytes[150]), (stride, 54));
        assert_eq!(engine.metrics.value.sampling.saved, 1);
        engine.configure(Settings { dedup: DedupMode::Off, ..engine.settings });
        assert!(engine.latest_frame.is_none());
        engine.live_source = false;
        engine.settings.dedup = mode;
        assert_eq!(engine.dedup_mode(format), DedupMode::Off);
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn static_capture_reuses_texture_and_shows_first_motion_without_a_stale_pair() {
    use crate::video::{BufferPool, PixelFormat, Rate};
    let pool = BufferPool::default();
    for mode in [DedupMode::HalfRate, DedupMode::Auto] {
        for (rate, resume) in [(Rate::FPS_60, 120u64), (Rate::FPS_5994, 121)] {
            let format = VideoFormat {
                width: 128,
                height: 64,
                rate,
                pixel: PixelFormat::Nv12,
                full_range: false,
                transfer: Default::default(),
            };
            let gpu = Gpu::new(HWND::default()).unwrap();
            gpu.set_format(format).unwrap();
            let settings = Settings { dedup: mode, ..Settings::simulation() };
            let mut engine = Engine::new(gpu, settings, Instant::now(), None, true, true);
            engine.format = Some(format);
            let picture = |marker| {
                let mut pixels = pool.buffer(format.byte_len());
                pixels.bytes.fill(64);
                pixels.bytes[150] = marker;
                Arc::new(pixels)
            };
            let frame = |sequence, pixels| CaptureFrame {
                file_release: None,
                format,
                sequence,
                pts: rate.time(sequence),
                arrival: Instant::now(),
                copy_time: Duration::ZERO,
                pixels,
            };
            for (start, marker) in [(0, 18), (4, 42)] {
                let moving = picture(marker);
                for sequence in start..start + 4 {
                    engine.slots.clear();
                    engine.accept(frame(sequence, moving.clone()), None, InputSample::Original).unwrap();
                }
            }
            let still = picture(64);
            engine.slots.clear();
            engine.accept(frame(8, still.clone()), None, InputSample::Original).unwrap();
            let texture = engine.latest_frame.as_ref().unwrap().texture.clone();
            for sequence in 9..resume {
                engine.slots.clear();
                engine.accept(frame(sequence, still.clone()), None, InputSample::Original).unwrap();
                assert!(Rc::ptr_eq(&texture, &engine.latest_frame.as_ref().unwrap().texture));
            }
            if mode == DedupMode::Auto {
                assert_eq!(engine.metrics.value.unique, 3);
            } else {
                // Entry depends on the measured content spacing, then
                // static refresh must use the requested cadence.
                let stats = engine.metrics.value.sampling;
                assert_eq!(stats.picked, 3);
                assert_eq!(engine.metrics.value.unique, 3 + stats.holds);
                assert!((stats.holds * 2).abs_diff(resume - 12) <= 2);
            }
            assert!(engine.cadence.period(Duration::ZERO).abs_diff(rate.time(4)) <= Duration::from_nanos(1));
            assert_eq!(engine.frame_decision(&frame(resume + 2, picture(92)), 0).change, Change::Resume);
            let motion = frame(resume, picture(92));
            assert_eq!(engine.frame_decision(&motion, 0).change, Change::Resume);
            engine.accept(motion, None, InputSample::Original).unwrap();
            let real = &engine.slots.front().unwrap();
            assert!(real.previous.is_none() && real.reference.discontinuity);
            assert_eq!((real.reference.sequence, real.reference.pts), (resume, rate.time(resume)));
            assert!(!Rc::ptr_eq(&texture, &real.reference.texture));
        }
    }
}

#[test]
#[ignore = "Requires a D3D12 adapter"]
fn continuous_static_capture_reuses_the_source_when_hdr_light_changes() {
    use crate::video::{BufferPool, PixelFormat, Rate, Transfer};
    let format = VideoFormat {
        width: 128,
        height: 32,
        rate: Rate::FPS_60,
        pixel: PixelFormat::P010,
        full_range: false,
        transfer: Transfer::Pq,
    };
    let gpu = Gpu::new(HWND::default()).unwrap();
    gpu.set_format(format).unwrap();
    // This test exercises automatic deduplication. New profiles start
    // with it disabled and must still submit duplicate originals.
    let mut engine = Engine::new(
        gpu,
        Settings { generation_enabled: false, dedup: DedupMode::Auto, ..Settings::default() },
        Instant::now(),
        None,
        true,
        true,
    );
    engine.format = Some(format);
    let pool = BufferPool::default();
    let frame = |sequence, max_cll| {
        let mut pixels = pool.buffer(format.byte_len());
        pixels.color.max_cll = max_cll;
        for (index, out) in pixels.bytes.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let value = if index < (format.width * format.height) as usize {
                565 + (index % format.width as usize) as u16
            } else {
                512
            };
            out.copy_from_slice(&(value << 6).to_le_bytes());
        }
        CaptureFrame {
            format,
            sequence,
            pts: format.rate.time(sequence),
            arrival: Instant::now(),
            copy_time: Duration::ZERO,
            file_release: None,
            pixels: Arc::new(pixels),
        }
    };
    engine.accept(frame(0, 1000), None, InputSample::Original).unwrap();
    let original = engine.latest_frame.as_ref().unwrap().clone();
    let before = engine.gpu.read_hdr_row(&original.texture, format.width, false, 0);
    engine.slots.clear();
    for sequence in 1..=60 {
        let still = frame(sequence, 1000);
        assert_eq!(engine.frame_decision(&still, 0).change, Change::Repeat, "sequence {sequence}");
        engine.accept(still, None, InputSample::Original).unwrap();
    }
    assert!(!engine.redraw_pending && engine.slots.is_empty());
    let relit = frame(61, 400);
    assert_eq!(engine.frame_decision(&relit, 0).change, Change::DisplayMapping);
    engine.accept(relit, None, InputSample::Original).unwrap();
    assert!(engine.redraw_pending);
    assert!(Rc::ptr_eq(engine.latest_frame.as_ref().unwrap(), &original));
    assert_eq!(engine.metrics.value.unique, 1);
    let after = engine.gpu.read_hdr_row(&original.texture, format.width, false, 0);
    assert_ne!(before, after, "The retained P010 texture must use the new peak in its SDR mapping");
    engine.redraw_current();
    assert_eq!(engine.slots.len(), 1);
    let held = engine.slots.front().unwrap();
    assert!(held.redraw && held.previous.is_none() && Rc::ptr_eq(&held.reference, &original));
    let still = frame(62, 400);
    assert_eq!(engine.frame_decision(&still, 0).change, Change::Repeat);
    engine.accept(still, None, InputSample::Original).unwrap();
    assert!(!engine.redraw_pending);
    for sequence in [62, 61, 78] {
        assert_eq!(engine.frame_decision(&frame(sequence, 400), 0).change, Change::Cut);
    }
    engine.accept(frame(78, 400), None, InputSample::Original).unwrap();
    assert_eq!(engine.metrics.value.unique, 2);
    assert!(engine.latest_frame.as_ref().unwrap().discontinuity);
}

#[test]
fn upload_path_requires_a_tail_benefit_and_recovers_after_congestion() {
    let period = Duration::from_millis(16);
    let ms = Duration::from_millis;
    for staged_cost in [2, 11] {
        let mut p = adapt::UploadPath::default();
        for i in 0..40 {
            p.observe(true, ms(if i == 3 { 12 } else { 1 }), ms(1), period);
            assert!(!p.stage(true, period, period));
        }
        for _ in 0..32 {
            p.observe(true, ms(9), ms(1), period);
        }
        assert!(!p.stage(true, ms(1), period));
        assert!(p.stage(true, period, period));
        for _ in 0..12 {
            p.observe(false, ms(1), ms(staged_cost), period);
        }
        assert_eq!(p.stage(true, period, period), staged_cost == 2);
        assert_eq!(p.selected(), staged_cost == 2);
        if p.selected() {
            for _ in 0..610 {
                assert!(p.stage(true, ms(1), period));
            }
            assert!(!p.stage(true, period, period));
            for _ in 0..12 {
                p.observe(true, ms(1), ms(1), period);
            }
            assert!(!p.stage(true, period, period));
            assert!(!p.selected());
        }
        assert!(p.stage(false, period, period));
    }
}

#[test]
fn capture_color_switch_keeps_audio_but_transport_changes_reset_it() {
    use crate::video::{PixelFormat, Rate, Transfer};
    let pq = VideoFormat {
        width: 3840,
        height: 2160,
        rate: Rate::FPS_5994,
        pixel: PixelFormat::P010,
        full_range: false,
        transfer: Transfer::Pq,
    };
    let hlg = VideoFormat { transfer: Transfer::Hlg, ..pq };
    let sdr = VideoFormat { transfer: Transfer::Sdr, full_range: true, ..pq };
    assert!(continuous_capture_clock(true, Some(sdr), pq));
    assert!(continuous_capture_clock(true, Some(pq), hlg));
    assert!(continuous_capture_clock(true, Some(hlg), sdr));
    assert!(!continuous_capture_clock(false, Some(sdr), pq));
    assert!(!continuous_capture_clock(true, None, pq));
    for next in [
        VideoFormat { rate: Rate::FPS_60, ..pq },
        VideoFormat { width: 1920, ..pq },
        VideoFormat { height: 1080, ..pq },
        VideoFormat { pixel: PixelFormat::Nv12, ..sdr },
    ] {
        assert!(!continuous_capture_clock(true, Some(hlg), next));
    }
}

#[test]
fn xess_flow_keeps_headroom_before_the_next_original() {
    let arrival = Instant::now();
    for hz in [23.976, 30.0, 59.94, 60.0, 120.0, 144.0] {
        let source = Duration::from_secs_f64(1.0 / hz);
        let deadline = xess_flow_deadline(arrival, source, PRESENT_LEAD);
        assert_eq!(deadline + PRESENT_LEAD, arrival + source);
        assert!(deadline > arrival + source / 2);
    }
}

#[test]
fn xess_file_lead_is_bounded_and_leaves_zero_motion_unchanged() {
    let tick = Duration::from_millis(8);
    for factor in 2..=4 {
        let source = tick * factor;
        for wait in [Duration::ZERO, tick / 2, source] {
            let mut f = adapt::FileTiming::default();
            assert_eq!(f.xell(wait, wait, tick, source, Duration::ZERO, true), tick + source / 2);
            assert_eq!(f.xell(wait, wait, tick, source, Duration::ZERO, false), tick);
        }
    }
    assert_eq!(adapt::FileTiming::default().xell(tick, tick, tick, tick, Duration::ZERO, false), tick);
}

#[test]
fn transport_clock_rejects_callback_jitter_and_tracks_fractional_drift() {
    let start = Instant::now();
    let mut clock = LivePairClock::default();
    let declared = crate::video::Rate::FPS_60.time(2);
    let actual = crate::video::Rate::FPS_5994.time(2);
    for i in 0..600u32 {
        let at = actual * i;
        let stamped = at + Duration::from_millis(if i % 2 == 0 { 0 } else { 4 });
        let anchor = clock.transport_anchor(stamped, start + stamped, declared);
        assert!((anchor - start).abs_diff(at) < Duration::from_millis(2));
    }
    let next = actual * 630;
    assert_eq!(clock.transport_anchor(next, start + next, declared), start + next);
}

#[test]
fn live_pair_clock_filters_delivery_jitter_and_reanchors_after_a_gap() {
    let start = Instant::now();
    let tick = Duration::from_millis(16);
    let mut clock = LivePairClock::default();
    assert_eq!(clock.anchor(tick, start, tick), start);
    let expected = start + tick * 2;
    let jitter = Duration::from_millis(4);
    assert_eq!(clock.anchor(tick * 3, expected + jitter, tick), expected + jitter / 8);
    let recovered = start + Duration::from_secs(1);
    assert_eq!(clock.anchor(tick * 5, recovered, tick), recovered);
    assert_eq!(clock.anchor(Duration::ZERO, recovered + tick, tick), recovered + tick);
    assert_eq!(clock.display_credit(None, tick), Duration::ZERO);
    for _ in 0..40 {
        clock.display_credit(Some(tick * 2), tick);
    }
    assert_eq!(clock.display_credit(Some(tick * 2), tick), tick);
    assert_eq!(clock.display_credit(None, tick), tick - tick / 32);
}

#[test]
fn fast_live_pairs_cover_warmup_and_release_unused_time() {
    let mut clock = LivePairClock::default();
    let tick = Duration::from_micros(8342);
    let initial = clock.phase(tick, 2 * tick, example_costs(), Duration::ZERO);
    assert!(initial + tick > Duration::from_millis(19));
    for _ in 0..48 {
        clock.observe(Duration::from_millis(7));
        clock.phase(tick, 2 * tick, example_costs(), Duration::ZERO);
    }
    assert_eq!(clock.phase(tick, 2 * tick, example_costs(), Duration::ZERO), Duration::from_millis(7) + BUSY_RETRY);
    assert_eq!(LivePairClock::default().phase(tick, tick, example_costs(), Duration::ZERO), tick * 5 / 8);
}

#[test]
fn live_pair_phase_uses_recent_readiness_and_moves_less_than_a_tick() {
    let tick = Duration::from_millis(16);
    let fast = Duration::from_millis(4);
    let mut clock = LivePairClock::default();
    let mut previous = clock.phase(tick, tick, example_costs(), Duration::ZERO);
    for _ in 0..40 {
        clock.observe(fast);
        let phase = clock.phase(tick, tick, example_costs(), Duration::ZERO);
        assert!(phase.abs_diff(previous) <= tick / 32);
        previous = phase;
    }
    assert_eq!(previous, fast + BUSY_RETRY);
    clock.observe(tick * 4);
    assert_eq!(clock.phase(tick, tick, example_costs(), Duration::ZERO), previous);
    for _ in 0..40 {
        clock.observe(tick * 4);
        previous = clock.phase(tick, tick, example_costs(), Duration::ZERO);
    }
    assert_eq!(previous, tick - PRESENT_LEAD);
    // A balanced 2x pair can use the whole source interval for upload and
    // generation, then release that headroom again when the GPU recovers.
    for _ in 0..64 {
        clock.observe(tick * 4);
        previous = clock.phase(tick, tick * 2, example_costs(), Duration::ZERO);
    }
    assert_eq!(previous, tick * 2 - PRESENT_LEAD);
    for _ in 0..100 {
        clock.observe(fast);
        previous = clock.phase(tick, tick * 2, example_costs(), Duration::ZERO);
    }
    assert_eq!(previous, fast + BUSY_RETRY);
}

#[test]
fn xess_flow_covers_slow_search_after_upload_without_extending_on_retries() {
    let arrival = Instant::now();
    let period = Duration::from_secs_f64(1.0 / 30.0);
    let deadline = xess_flow_deadline(arrival, period, PRESENT_LEAD);
    let after_upload = arrival + Duration::from_millis(7);
    assert!(after_upload > arrival + period / 4 - PRESENT_LEAD);
    assert!(after_upload + Duration::from_millis(22) < deadline);
    assert!(after_upload + Duration::from_millis(25) > deadline);
}

#[test]
fn balanced_vsync_accounts_for_work_already_done_and_bounds_late_pairs() {
    let arrival = Instant::now();
    let ms = Duration::from_millis;
    for hz in [60.0, 60_000.0 / 1001.0, 120.0] {
        let period = Duration::from_secs_f64(1.0 / hz);
        let now = arrival + ms(3);
        let due = |i, sync| balanced_due(arrival, now, period, i, sync);
        assert_eq!(due(0, DisplaySync::Vsync), now);
        for index in 1..=3 {
            assert_eq!(due(index, DisplaySync::Vsync), arrival + period * index);
            assert_eq!(due(index, DisplaySync::Vrr), now + period * index);
        }
        let late = arrival + period * 3;
        assert_eq!(balanced_due(arrival, late, period, 1, DisplaySync::Vsync), late + period - period / 2);
    }
}

#[test]
fn rapid_switches_apply_the_latest_backend_and_allow_live_motion_changes() {
    let now = Instant::now();
    let vfg = Settings::simulation();
    let mut nvofa = Settings { backend: Backend::Xess, ..vfg };
    nvofa.flow.enabled = true;
    let mut fidelityfx = nvofa;
    fidelityfx.flow.provider = crate::settings::FlowProvider::FidelityFx;
    let mut updates = Updates::default();

    updates.push(Command::Settings(nvofa), now);
    assert_eq!(updates.take_settings(vfg, now), (None, Some(now + BACKEND_SWITCH_SETTLE)));
    let next = now + Duration::from_millis(100);
    updates.push(Command::Settings(fidelityfx), next);
    let windowed = Viewport { width: 1280, height: 720, fullscreen: false };
    let fullscreen = Viewport { fullscreen: true, ..windowed };
    updates.push(Command::Resize(windowed), now);
    updates.push(Command::Resize(fullscreen), next);
    let due = next + BACKEND_SWITCH_SETTLE;
    assert_eq!(updates.take_settings(vfg, now + BACKEND_SWITCH_SETTLE), (None, Some(due)));
    assert_eq!(updates.take_settings(vfg, due), (Some(fidelityfx), None));
    assert_eq!(updates.take_settings(vfg, due), (None, None));
    assert_eq!(updates.size.take(), Some(fullscreen));

    updates.push(Command::Settings(vfg), due);
    assert_eq!(updates.take_settings(fidelityfx, due), (None, Some(due + BACKEND_SWITCH_SETTLE)));
    updates.push(Command::Settings(nvofa), due);
    assert_eq!(updates.take_settings(fidelityfx, due), (Some(nvofa), None));

    let active = Settings { neural_rendering: true, ..vfg };
    let mut tuned = active;
    tuned.nr_tuning.intensity = 30;
    updates.push(Command::Settings(tuned), now);
    tuned.nr_tuning.intensity = 25;
    updates.push(Command::Settings(tuned), next);
    assert_eq!(updates.take_settings(active, next), (None, Some(due)));
    assert_eq!(updates.take_settings(active, due), (Some(tuned), None));
}

#[test]
fn nr_model_creation_restores_only_a_working_feature() {
    use crate::settings::{NrEdition, NrPreset};
    let b = NrModel { edition: NrEdition::Compatible, preset: NrPreset::B };
    let a = NrModel { preset: NrPreset::A, ..b };
    let mut attempts = Vec::new();
    let result = activate_nr(a, Some(b), |m| {
        attempts.push(m);
        if m == a { Err("CreateFeature failed".into()) } else { Ok(m.edition as u32) }
    });
    assert_eq!(attempts, [a, b]);
    assert!(
        matches!(result, NrActivation::Restored(model, reason) if model == b && reason.contains("CreateFeature failed"))
    );
    let both = activate_nr(a, Some(b), |m| Err(format!("failure {}", m.preset.name())));
    assert!(
        matches!(both, NrActivation::Failed(reason) if reason.contains("failure A") && reason.contains("failure B"))
    );
    assert!(matches!(activate_nr(a, None, |_| Err("no device".into())), NrActivation::Failed(_)));
    assert!(matches!(activate_nr(a, Some(b), |_| Ok(0)), NrActivation::Off));
}

#[test]
fn scanout_hold_requires_a_current_present() {
    let hold = ScanoutHold { until: Instant::now(), present_id: u32::MAX, submitted_qpc: 1000, original: None };
    let sample = |present_id, sync_qpc| ScanoutSample { present_id, sync_qpc, ..ScanoutSample::default() };
    assert!(!hold.confirmed(sample(u32::MAX - 1, 1010)));
    assert!(!hold.confirmed(sample(u32::MAX, 990)));
    assert!(!hold.confirmed(sample(0, 1010)));
    assert!(hold.confirmed(sample(u32::MAX, 1010)));
    assert!(!hold.confirmed(sample(1, 1010)));
}

#[test]
fn sync_falls_back_only_when_the_swap_chain_lacks_tearing_support() {
    assert_eq!(effective_sync(DisplaySync::Vsync, true), DisplaySync::Vsync);
    assert_eq!(effective_sync(DisplaySync::Vsync, false), DisplaySync::Vsync);
    assert_eq!(effective_sync(DisplaySync::Vrr, true), DisplaySync::Vrr);
    assert_eq!(effective_sync(DisplaySync::Vrr, false), DisplaySync::Vsync);
}

#[test]
fn competitive_budget_tracks_recovery_without_cooldown() {
    let mut budget = CompetitiveBudget::default();
    for millis in [1, 4, 2, 3, 11] {
        assert!(!budget.complete(Duration::from_millis(millis)));
    }
    for _ in 0..20 {
        budget.missed();
    }
    assert_eq!(budget.estimated(), Duration::from_millis(4));
    assert!(budget.complete(Duration::from_millis(3)));
    assert!(!budget.complete(Duration::from_millis(3)));
}

#[test]
fn competitive_priority_ends_at_the_existing_deadline() {
    for hz in [60.0, 60_000.0 / 1001.0, 120.0] {
        let tick = Duration::from_secs_f64(1.0 / hz);
        let window = CompetitiveWindow::new(Instant::now(), tick, None, Duration::from_millis(1));
        assert!(!window.imminent(window.deadline - tick / 2 - Duration::from_micros(1), tick));
        assert!(window.imminent(window.deadline - tick / 2, tick));
        assert!(window.imminent(window.deadline - Duration::from_micros(1), tick));
        assert!(!window.imminent(window.deadline, tick));
        assert!(!window.imminent(window.deadline + tick, tick));
    }
}

#[test]
fn competitive_deadline_reserves_room_at_60_120_and_fractional_rates() {
    let now = Instant::now();
    for hz in [60.0, 120.0, 60_000.0 / 1001.0] {
        let period = Duration::from_secs_f64(1.0 / hz);
        let refresh = now + period / 2;
        let phase = CompetitiveWindow::new(now, period, Some(refresh), Duration::from_millis(1));
        assert_eq!(phase.deadline + PRESENT_LEAD, refresh);
        assert_eq!(phase.original_after, refresh + AFTER_VBLANK);
        let fallback = CompetitiveWindow::new(now, period, Some(now + period * 2), Duration::from_millis(1));
        assert_eq!(fallback.original_after, now + period);
        assert!(fallback.deadline < fallback.original_after);
        let insufficient = CompetitiveWindow::new(now, period, Some(refresh), period);
        assert_eq!(insufficient.deadline, fallback.deadline);
    }
}

#[test]
fn fixed_lock_allocates_ordered_slots_across_supported_refresh_rates() {
    let anchor = Instant::now();
    for (period, stride) in [(16_667, 1), (8_333, 1), (8_333, 2), (4_167, 2)] {
        let grid = RefreshGrid { anchor, period: Duration::from_micros(period), index: u32::MAX - 1 };
        for offset in (0..period).step_by(250) {
            let now = anchor + Duration::from_micros(offset);
            let pair = LockedPair::new(
                grid,
                now,
                grid.period * stride,
                Duration::from_millis(3),
                None,
                now + grid.period * (stride + 2),
            )
            .unwrap();
            let (generated, original) = pair.interpolation.unwrap();
            assert!(generated.release() >= now + Duration::from_millis(3));
            assert!(generated.cutoff() < original.release());
            assert_eq!(original.index.wrapping_sub(generated.index), stride);
            assert_eq!(original.vblank - generated.vblank, grid.period * stride);
        }
    }
}

#[test]
fn fixed_lock_keeps_phase_through_fractional_drift_and_prioritizes_originals_under_load() {
    let anchor = Instant::now();
    let grid = RefreshGrid { anchor, period: Duration::from_micros(16_667), index: 100 };
    let source = Duration::from_micros(33_367);
    let mut last: Option<u32> = None;
    let mut slips = 0;
    for frame in 0..1200 {
        let now = anchor + frame * source;
        let elapsed = ((now - anchor).as_nanos() / grid.period.as_nanos()) as u32;
        let current = RefreshGrid { anchor: anchor + grid.period * elapsed, index: grid.index + elapsed, ..grid };
        let pair =
            LockedPair::new(current, now, source / 2, Duration::from_millis(4), last, now + grid.period * 3).unwrap();
        let (generated, original) = pair.interpolation.unwrap();
        if let Some(previous) = last {
            let step = generated.index.wrapping_sub(previous);
            assert!((1..=2).contains(&step));
            slips += step - 1;
        }
        last = Some(original.index);
    }
    assert!((1..=3).contains(&slips));

    let now = anchor + Duration::from_millis(10);
    let pair = LockedPair::new(grid, now, source / 2, Duration::from_millis(45), None, now + source).unwrap();
    assert!(pair.interpolation.is_none());
    let pair = LockedPair::new(grid, now, source / 2, Duration::from_millis(4), None, now + source).unwrap();
    assert!(pair.interpolation.is_none());
    assert!(LockedPair::new(grid, now, Duration::from_millis(22), Duration::ZERO, None, now + source).is_none());
}

#[test]
fn balanced_uses_the_last_open_tick_without_exceeding_the_requested_multiplier() {
    assert_eq!(balanced_fraction(1, 2, Some(2)), 0.5);
    assert_eq!(balanced_fraction(1, 2, Some(3)), 2.0 / 3.0);
    assert_eq!(balanced_fraction(1, 2, None), 0.5);
    assert_eq!(balanced_fraction(1, 3, Some(3)), 1.0 / 3.0);
    assert_eq!(balanced_fraction(2, 3, Some(3)), 2.0 / 3.0);
    assert_eq!(balanced_fraction(3, 4, None), 0.75);
}

#[test]
fn balanced_pairs_stay_one_tick_apart_and_drain_on_native_input() {
    let start = Instant::now();
    let tick = Duration::from_micros(16_667);
    let phase = tick * 5 / 8;
    let end = balanced_vsync_due(None, start, tick, phase, Some(2), 2).unwrap();
    assert!(end - start > tick && end - start < tick * 2);
    assert_eq!(balanced_vsync_due(None, start, tick, phase, Some(3), 2), Some(end));
    assert_eq!(balanced_vsync_due(None, start, tick, phase, Some(1), 2), None);
    assert_eq!(balanced_vsync_due(Some(end), start + tick, tick, phase, None, 2), None);
    assert_eq!(balanced_vsync_due(Some(end), start + tick, tick, phase, Some(3), 3), None);
    let mut due = Some(end);
    for n in 1..=16 {
        let arrival = start + tick * n;
        let next = balanced_vsync_due(due, arrival, tick, phase, Some(1), 2);
        if let Some((old, new)) = due.zip(next) {
            assert_eq!(new - old, tick - tick / 8);
            assert!(new - arrival < end - start);
        }
        due = next;
    }
    assert!(due.is_none());
}

#[test]
fn display_probe_rejects_old_modes_and_other_monitors() {
    let (requests, pending) = std::sync::mpsc::sync_channel(1);
    let (results, samples) = std::sync::mpsc::channel();
    let mut probe = DisplayProbe { requests, samples, epoch: 0 };
    let status =
        crate::gpu::VrrStatus { mode: None, supported: Some(true), possible: true, requested: true, active: true };
    results.send((1, 0, Some(status))).unwrap();
    probe.invalidate();
    results.send((2, 1, Some(status))).unwrap();
    assert_eq!(probe.poll(1), None);
    assert_eq!(pending.recv().unwrap(), (1, 1));

    results.send((1, 1, Some(status))).unwrap();
    results.send((1, 1, None)).unwrap();
    assert_eq!(probe.poll(1), None);
    results.send((1, 1, Some(status))).unwrap();
    assert_eq!(probe.poll(1), Some(status));
}

#[test]
fn budget_percentiles_preserve_eviction_order_across_wraparound() {
    let mut samples = VecDeque::with_capacity(READY_SAMPLES);
    for i in 0..128 {
        if samples.len() == READY_SAMPLES {
            samples.pop_front();
        }
        samples.push_back(Duration::from_micros((i * 43) % 73));
        let original = samples.clone();
        let mut sorted: Vec<_> = samples.iter().copied().collect();
        sorted.sort_unstable();
        for rank in [80, 90] {
            let expected = sorted[(samples.len() * rank).div_ceil(100) - 1];
            assert_eq!(duration_percentile::<READY_SAMPLES>(&samples, rank), expected);
        }
        assert_eq!(samples, original);
    }
}
