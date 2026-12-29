use super::*;

#[test]
fn recent_output_rates_include_sdk_frames_stalls_and_idle_expiry() {
    let mut window = OutputWindow::default();
    let mut scratch = Vec::new();
    let start = Instant::now();
    for i in 0..31 {
        window.push(start + Duration::from_millis(i * 32), 2, None);
    }
    let (fps, low, details) = window.rates(start + Duration::from_millis(960), &mut scratch);
    assert!((fps.unwrap() - 62.5).abs() < 1e-9);
    assert_eq!(low, None);
    assert_eq!(details, PacingDetails::default());
    window.push(start + Duration::from_millis(1024), 2, None);
    let (fps, low, _) = window.rates(start + Duration::from_millis(1024), &mut scratch);
    assert!(fps.unwrap() > 60.0);
    assert_eq!(low, None);
    for i in 1..=200 {
        window.push(start + Duration::from_millis(1024 + i * 32), 2, None);
    }
    assert_eq!(window.rates(start + Duration::from_millis(7424), &mut scratch).1, None);
    assert_eq!(window.rates(start + Duration::from_secs(12), &mut scratch), (None, None, PacingDetails::default()));
}

#[test]
fn one_percent_low_uses_real_frame_times_and_weights_the_fractional_tail() {
    let mut stable = vec![16.; 99];
    assert_eq!(one_percent_low(&mut stable), None);
    stable.push(16.);
    assert_eq!(one_percent_low(&mut stable), Some(62.5));
    stable[0] = 64.;
    assert_eq!(one_percent_low(&mut stable), Some(15.625));
    stable.push(16.);
    assert!((one_percent_low(&mut stable).unwrap() - 1010. / 64.16).abs() < 1e-10);
    let mut periodic: Vec<_> = (0..1_000).map(|i| if i % 100 == 0 { 48. } else { 16. }).collect();
    assert_eq!(one_percent_low(&mut periodic), Some(1000. / 48.));
}

#[test]
fn low_and_stutters_recover_in_ten_seconds_but_frame_low_remembers_thirty() {
    let mut window = OutputWindow::default();
    let start = Instant::now();
    let mut at = start;
    let threshold = Some(Duration::from_millis(25));
    window.push(at, 1, threshold);
    let mut scratch = Vec::new();
    for i in 0..320 {
        at += Duration::from_millis(if i < 4 { 80 } else { 10 });
        window.push(at, 1, threshold);
    }
    let (fps, low, details) = window.rates(at, &mut scratch);
    assert!((fps.unwrap() - 100.).abs() < 1e-8);
    assert!(low.unwrap() < 25.);
    assert_eq!(details, PacingDetails { frame_low: Some(12.5), longest_ms: Some(80.), stutters: Some(1) });
    for _ in 0..1000 {
        at += Duration::from_millis(10);
        window.push(at, 1, threshold);
    }
    let (_, low, details) = window.rates(at, &mut scratch);
    assert_eq!(low, Some(100.));
    assert_eq!((details.longest_ms, details.stutters), (Some(10.), Some(0)));
    assert!(details.frame_low.unwrap() < 100.);
    for _ in 0..2001 {
        at += Duration::from_millis(10);
        window.push(at, 1, threshold);
    }
    assert_eq!(window.rates(at, &mut scratch).2.frame_low, Some(100.));
    let mut metrics = Metrics::new();
    metrics.output_submitted = window;
    metrics.reset_present_history();
    assert_eq!(metrics.output_submitted.rates(at, &mut scratch), (None, None, PacingDetails::default()));
}

#[test]
fn compare_windowed_and_per_frame_lows_on_identical_display_times() {
    // Accumulate refresh ticks to avoid drift from rounding individual intervals.
    let run = |name: &str, hz: u32, gaps: &dyn Fn(u32) -> u32| {
        let threshold =
            Snapshot { target_fps: 60., monitor_hz: Some(hz.into()), ..Default::default() }.stutter_threshold();
        let mut window = OutputWindow::default();
        let start = Instant::now();
        let mut at = start;
        let mut ticks = 0;
        window.push(at, 1, threshold);
        for i in 0..1800 {
            ticks += gaps(i);
            at = start + Duration::from_secs_f64(f64::from(ticks) / f64::from(hz));
            window.push(at, 1, threshold);
        }
        let (fps, low, details) = window.rates(at, &mut Vec::new());
        let (raw, low) = (details.frame_low.unwrap(), low.unwrap());
        let (longest, stutters) = (details.longest_ms.unwrap(), details.stutters.unwrap());
        eprintln!(
            "{name}: FPS {:.2}, frame low {raw:.2}, windowed low {low:.2}, max {longest:.2} ms, stutters {stutters}",
            fps.unwrap()
        );
        (raw, low, longest, stutters)
    };
    let (raw, low, _, count) = run("steady 60", 120, &|_| 2);
    assert!((raw - 60.).abs() < 0.01 && (low - 60.).abs() < 0.01 && count == 0);
    for (period, expected) in [(200, 48.), (100, 40.)] {
        let (raw, low, max, count) = run(&format!("catch up every {period}"), 120, &|i| match i % period {
            50 => 3,
            51 => 1,
            _ => 2,
        });
        assert!((raw - expected).abs() < 0.01 && (55.0..60.0).contains(&low));
        assert_eq!((max, count), (25., 0));
    }
    let (raw, low, _, count) = run("60 on 144 Hz", 144, &|i| [2, 3, 2, 3, 2][i as usize % 5]);
    assert!((raw - 48.).abs() < 0.01 && low > 56. && count == 0);
    let (_, low, max, count) = run("100 ms hitch", 120, &|i| if i == 1500 { 12 } else { 2 });
    assert!(low < 40.);
    assert_eq!((max, count), (100., 1));
    let (raw, low, _, count) = run("sustained 30", 120, &|_| 4);
    assert!((raw - 30.).abs() < 0.01 && (low - 30.).abs() < 0.01 && count == 1);
}

#[test]
fn stutters_use_each_intervals_target_floor_and_display_cap() {
    let mut s = Snapshot { target_fps: 120., ..Default::default() };
    assert_eq!(s.stutter_threshold(), Some(Duration::from_millis(25)));
    let mut window = OutputWindow::default();
    let start = Instant::now();
    for ms in [0, 24, 49, 75, 90, 115] {
        window.push(start + Duration::from_millis(ms), 1, s.stutter_threshold());
    }
    s.monitor_hz = Some(50.);
    assert_eq!(s.stutter_threshold(), Some(Duration::from_millis(40)));
    for ms in [150, 190, 232] {
        window.push(start + Duration::from_millis(ms), 1, s.stutter_threshold());
    }
    let (_, low, details) = window.rates(start + Duration::from_millis(232), &mut Vec::new());
    assert_eq!(low, None);
    assert_eq!(details, PacingDetails { frame_low: None, longest_ms: Some(42.), stutters: Some(3) });
    s.target_fps = 0.;
    assert_eq!(s.stutter_threshold(), None);
}

#[test]
fn dashboard_stage_tails_follow_visibility_and_clear_without_losing_session_data() {
    let mut m = Metrics::new();
    let index = Stage::Flow as usize;
    m.add(Stage::Flow, Duration::from_millis(77));
    m.set_dashboard(true);
    assert_eq!(m.live_snapshot().stages[index], None);
    for i in 1..=100 {
        m.add(Stage::Flow, Duration::from_millis(i));
    }
    assert_eq!(m.live_snapshot().stages[index], Some([50., 95.]));
    m.reset_flow_meter();
    assert_eq!(m.live_snapshot().stages[index], None);
    m.set_dashboard(false);
    assert!(m.snapshot().stages[index].is_some());
}

#[test]
fn proxy_display_intervals_count_each_output_without_assigning_an_input_latency() {
    let mut metrics = Metrics::new();
    let now = Instant::now();
    let start = now - Duration::from_millis(1600);
    for i in 0..=100u32 {
        let ticks = 1000 + u64::from(i) * 16;
        let sample = ScanoutSample {
            present_id: i + 1,
            present_refresh: i + 1,
            sync_refresh: i + 1,
            sync_qpc: ticks,
            observed_qpc: ticks,
        };
        assert_eq!(metrics.scanout(sample, start + Duration::from_millis(ticks - 1000), ticks, 1000, 62.5, true), None);
    }
    let report = metrics.live_snapshot();
    let (fps, low, estimated) = report.live_output;
    assert!(!estimated && (fps.unwrap() - 62.5).abs() < 1e-8);
    assert_eq!(low, Some(62.5));
    assert_eq!(report.displayed, 101);
    assert_eq!((report.scanout.original_frames, report.scanout.generated_frames), (0, 0));
    assert!(report.scanout.original_ms.is_none());
}

#[test]
fn losing_display_statistics_only_estimates_throughput() {
    let mut m = Metrics::new();
    let now = Instant::now();
    for i in 0..=120 {
        m.output_submitted.push(now - Duration::from_millis((120 - i) * 10), 1, None);
    }
    m.lose_scanout_samples();
    let (fps, low, estimated) = m.live_snapshot().live_output;
    assert!(estimated && (fps.unwrap() - 100.).abs() < 1e-8);
    assert_eq!(low, None);
    for i in 0..=100 {
        m.output_displayed.push(now - Duration::from_millis((100 - i) * 16), 1, None);
    }
    let (fps, low, estimated) = m.live_snapshot().live_output;
    assert!(!estimated && (fps.unwrap() - 62.5).abs() < 1e-8);
    assert_eq!(low, Some(62.5));
}

#[test]
fn ui_low_uses_individually_timed_submissions_until_display_timing_is_ready() {
    let mut m = Metrics::new();
    let now = Instant::now();
    let check = |report: &Snapshot, fps: f64, low: f64, estimated: bool| {
        let (rate, tail, from_submit) = report.ui_output(true);
        assert!((rate.unwrap() - fps).abs() < 1e-8);
        assert!((tail.unwrap() - low).abs() < 1e-8);
        assert_eq!(from_submit, estimated);
    };
    for i in 0..=100 {
        if i == 100 {
            assert_eq!(m.live_snapshot().ui_output(true).1, None);
        }
        m.output_submitted.push(now - Duration::from_millis((100 - i) * 10), 1, None);
    }
    let report = m.live_snapshot();
    check(&report, 100., 100., true);
    assert_eq!(report.ui_output(false), (None, None, false));
    assert_eq!(report.live_output.1, None);
    assert_eq!(report.live_pacing, PacingDetails::default());
    for i in 0..=100 {
        m.output_displayed.push(now - Duration::from_millis((100 - i) * 16), 1, None);
        if i == 60 {
            check(&m.live_snapshot(), 62.5, 100., false);
        }
    }
    check(&m.live_snapshot(), 62.5, 62.5, false);
    m.lose_scanout_samples();
    check(&m.live_snapshot(), 100., 100., true);
    m.reset_present_history();
    assert_eq!(m.live_snapshot().ui_output(true).1, None);
    for i in 0..=120 {
        m.output_submitted.push(now - Duration::from_millis((120 - i) * 20), 2, None);
    }
    assert_eq!(m.live_snapshot().ui_output(true), (Some(100.), None, true));
}

#[test]
fn live_low_starts_at_first_generated_scanout_and_counts_subsequent_stalls() {
    let mut m = Metrics::new();
    m.value.target_fps = 60.;
    let start = Instant::now() - Duration::from_millis(4100);
    let mut ticks = 0u32;
    for id in 1..=162u32 {
        // One original every other refresh during loading, then a mix of
        // originals and generated frames. The final interval really stalls.
        ticks += if id <= 60 || id == 162 { 2 } else { 1 };
        let qpc = u64::from(ticks) * 1000;
        let now = start + Duration::from_secs_f64(qpc as f64 / 60_000.);
        let generated = id > 60 && id % 2 == 1;
        let frame = PresentFrame {
            kind: if generated { FrameKind::Generated } else { FrameKind::Original },
            sequence: id.into(),
            previous: None,
            arrival: now - Duration::from_millis(10),
            generation_ready: None,
            target_refresh: None,
        };
        let receipt = Presentation { submitted_id: id, submit_qpc: qpc - 100, queued: 1, ..Default::default() };
        m.present(now, frame, receipt, qpc, 60_000);
        let sample = ScanoutSample {
            present_id: id,
            present_refresh: ticks,
            sync_refresh: ticks,
            sync_qpc: qpc,
            observed_qpc: qpc,
        };
        m.scanout(sample, now, qpc, 60_000, 60., false);
        if id == 160 {
            let report = m.live_snapshot();
            assert_eq!(report.live_output.1, None);
            assert_eq!(report.ui_output(true).1, None);
        }
        if id == 161 {
            let (_, low, estimated) = m.live_snapshot().live_output;
            assert!(!estimated && (low.unwrap() - 60.).abs() < 0.01);
            assert!((m.snapshot().low_fps.unwrap() - 30.).abs() < 0.01);
        }
    }
    let report = m.live_snapshot();
    assert!((54.0..56.0).contains(&report.live_output.1.unwrap()));
    assert!(report.live_pacing.frame_low.unwrap() < 31.);
    assert_eq!(report.live_pacing.stutters, Some(1));
    m.reset_present_history();
    assert!(!m.generation_displayed);
    assert_eq!(m.live_snapshot().live_pacing, PacingDetails::default());
}

#[test]
fn meters_match_frame_ids_and_expire_stale_samples() {
    let mut m = Metrics::new();
    m.begin_upload(1, Duration::from_millis(2));
    m.begin_upload(2, Duration::from_millis(8));
    m.finish_upload(2, 3.0);
    assert_eq!(m.live_snapshot().live_ms.input, Some(11.0));
    m.add(Stage::Flow, Duration::from_millis(4));
    assert_eq!(m.live_snapshot().live_ms.flow, Some(4.0));
    m.reset_flow_meter();
    assert_eq!(m.live_snapshot().live_ms.flow, None);
    assert_eq!(m.live_snapshot().live_ms.input, Some(11.0));
    assert!(m.snapshot().stages[Stage::Flow as usize].is_some());
    for frame in [[1.0, -1.0, 7.0], [9.0, 1.0, -1.0], [1.0, -1.0, 1.0]] {
        m.enhancement(frame);
    }
    assert_eq!(m.snapshot().live_ms.enhancement, Some(8.0));
    assert!(m.live.enhancement.median(Instant::now() + Duration::from_secs(3), &mut m.live_scratch).is_none());
    m.reset_latency_samples();
    assert_eq!(m.snapshot().live_ms, LiveMeters::default());
}

#[test]
fn matches_only_original_dxgi_presentations_for_audio_sync() {
    let mut metrics = Metrics::new();
    let start = Instant::now();
    let queued = |id, submit_qpc| Presentation { submitted_id: id, submit_qpc, queued: 1, ..Default::default() };
    let frame = PresentFrame {
        kind: FrameKind::Original,
        sequence: 1,
        previous: None,
        arrival: start,
        generation_ready: None,
        target_refresh: Some(1),
    };
    metrics.present(start + Duration::from_millis(6), frame, queued(1, 104), 106, 1000);
    let generated =
        PresentFrame { kind: FrameKind::Generated, generation_ready: Some(start + Duration::from_millis(12)), ..frame };
    metrics.present(start + Duration::from_millis(16), generated, queued(2, 114), 116, 1000);
    assert_eq!(metrics.last_submission(), Some(start + Duration::from_millis(14)));
    let original =
        ScanoutSample { sync_qpc: 130, present_id: 1, present_refresh: 1, sync_refresh: 2, ..ScanoutSample::default() };
    assert_eq!(
        metrics.scanout(original, start + Duration::from_millis(31), 131, 1000, 60.0, false),
        Some(Duration::from_millis(13))
    );
    let generated =
        ScanoutSample { sync_qpc: 147, present_id: 2, present_refresh: 3, sync_refresh: 3, ..ScanoutSample::default() };
    assert_eq!(metrics.scanout(generated, start + Duration::from_millis(49), 149, 1000, 60.0, false), None);
    assert_eq!(metrics.scanout_delay(start + Duration::from_millis(49)), Some(Duration::from_millis(9)));
    assert_eq!(metrics.scanout_delay(start + Duration::from_secs(1)), None);
    let snapshot = metrics.snapshot();
    assert_eq!(snapshot.original_submit_ms, Some([4.0; 3]));
    assert_eq!(snapshot.scanout.original_ms, Some([13.0; 3]));
    assert_eq!(snapshot.scanout.generated_ready_ms, Some([35.0; 3]));
    assert_eq!((snapshot.scanout.original_frames, snapshot.scanout.generated_frames), (1, 1));
    assert_eq!((snapshot.display_lock.confirmed, snapshot.display_lock.missed), (1, 1));
    metrics.reset_present_history();
    assert_eq!(metrics.last_submission(), None);
    assert_eq!(metrics.snapshot().scanout.original_ms, Some([13.0; 3]));
    metrics.reset_latency_samples();
    assert_eq!(metrics.snapshot().scanout.original_ms, None);
}

#[test]
fn a_present_id_gap_can_still_prove_a_long_display_interval() {
    let mut metrics = Metrics::new();
    let start = Instant::now();
    let phase = |id, present_refresh, sync_refresh, sync_qpc| ScanoutSample {
        present_id: id,
        present_refresh,
        sync_refresh,
        sync_qpc,
        ..ScanoutSample::default()
    };
    let queued = Presentation { submitted_id: 1, submit_qpc: 101, queued: 1, ..Default::default() };
    let frame = PresentFrame {
        kind: FrameKind::Original,
        sequence: 1,
        previous: None,
        arrival: start,
        generation_ready: None,
        target_refresh: None,
    };
    metrics.present(start + Duration::from_millis(1), frame, queued, 101, 1000);
    let mut observe = |sample: ScanoutSample| {
        metrics.scanout(
            sample,
            start + Duration::from_millis(sample.sync_qpc - 100),
            sample.sync_qpc,
            1000,
            62.5,
            false,
        );
    };
    observe(phase(1, 1, 1, 116));
    observe(phase(1, 1, 2, 132));
    observe(phase(3, 3, 3, 148));
    observe(phase(5, 6, 6, 196));
    assert_eq!(metrics.display.0.as_slices().0, &[(32.0, true), (48.0, false)]);
    assert_eq!(metrics.value.scanout.dropped, 1);
    assert_eq!(metrics.value.scanout.ambiguous_intervals, 1);
    assert_eq!(metrics.value.scanout.repeated_refreshes, 2);
    let report = metrics.snapshot();
    assert_eq!(report.scanout.observed_fps, Some(25.0));
    assert_eq!(report.display_fps, None);
    assert_eq!(report.low_fps, None);
    assert_eq!(
        metrics.next_refresh(start + Duration::from_millis(97), start + Duration::from_millis(113)),
        Some(start + Duration::from_millis(128))
    );
    assert_eq!(metrics.next_refresh(start + Duration::from_millis(161), start + Duration::from_millis(163)), None);
}

#[test]
fn unknown_intervals_report_only_provable_losses_and_reset_on_a_gap_in_sampling() {
    let mut metrics = Metrics::new();
    let start = Instant::now();
    let frame = PresentFrame {
        kind: FrameKind::Original,
        sequence: 1,
        previous: None,
        arrival: start,
        generation_ready: None,
        target_refresh: None,
    };
    let queued = Presentation { submitted_id: 1, submit_qpc: 101, queued: 1, ..Default::default() };
    metrics.present(start + Duration::from_millis(1), frame, queued, 101, 1000);
    for (id, refresh, qpc) in [(1, 11, 116), (6, 13, 148), (7, 14, 164), (8, 15, 180)] {
        let sample = ScanoutSample {
            present_id: id,
            present_refresh: refresh,
            sync_refresh: refresh,
            sync_qpc: qpc,
            observed_qpc: qpc,
        };
        metrics.scanout(sample, start + Duration::from_millis(qpc - 100), qpc, 1000, 62.5, false);
    }
    let report = metrics.snapshot();
    assert_eq!(report.scanout.dropped, 3);
    assert_eq!(report.scanout.ambiguous_intervals, 1);
    assert!(report.low_fps.is_none());
    assert!(metrics.fixed_grid(start + Duration::from_millis(80)).is_none());

    metrics.lose_scanout_samples();
    let report = metrics.snapshot();
    assert!(report.display_fps.is_none());
    assert!(metrics.next_refresh(start + Duration::from_millis(80), start + Duration::from_millis(90)).is_none());
    assert_eq!(report.scanout.dropped, 3);
}

#[test]
fn changing_refresh_expires_fixed_predictions_and_updates_the_meter() {
    let mut m = Metrics::new();
    let now = Instant::now();
    m.value.monitor_hz = Some(120.0);
    for (i, qpc) in [100, 200, 300, 400, 600, 800].into_iter().enumerate() {
        let sample = ScanoutSample {
            sync_qpc: qpc,
            observed_qpc: qpc,
            sync_refresh: i as u32,
            present_refresh: i as u32,
            ..Default::default()
        };
        m.scanout(sample, now, qpc, 12_000, 120.0, false);
        if i == 3 {
            assert!(m.fixed_grid(now).is_some());
        }
    }
    assert_eq!(m.value.display_refresh_hz, Some(60.0));
    assert_eq!(m.value.monitor_hz, Some(120.0));
    assert!(m.fixed_grid(now).is_none() && m.next_refresh(now, now).is_none());
    m.value.display_sync = Some(DisplaySync::Vrr);
    let dropped = m.value.scanout.dropped;
    let sample =
        ScanoutSample { sync_qpc: 950, observed_qpc: 950, sync_refresh: 6, present_refresh: 6, present_id: 99 };
    assert!(m.scanout(sample, now, 950, 12_000, 120.0, false).is_none());
    assert_eq!(m.value.display_refresh_hz, Some(80.0));
    let duplicate = ScanoutSample { sync_qpc: 970, observed_qpc: 970, ..sample };
    m.scanout(duplicate, now, 970, 12_000, 120.0, false);
    assert_eq!(m.value.display_refresh_hz, Some(80.0));
    assert_eq!(m.value.scanout.dropped, dropped);
}

#[test]
fn four_refresh_hold_bridges_a_pending_receipt_without_fabricating_a_flip() {
    let start = Instant::now();
    let tick = Duration::from_micros(4167);
    let mut metrics = Metrics::new();
    for index in 1..=4 {
        let qpc = 4167 * u64::from(index);
        let sample = ScanoutSample {
            sync_qpc: qpc,
            observed_qpc: qpc,
            sync_refresh: index,
            present_refresh: index,
            ..ScanoutSample::default()
        };
        metrics.scanout(sample, start + tick * index, qpc, 1_000_000, 240.0, false);
    }
    let now = start + tick * 9;
    assert!(metrics.four_refresh_grid(now).is_none());
    let frame = PresentFrame {
        kind: FrameKind::Original,
        sequence: 1,
        previous: None,
        arrival: start,
        generation_ready: None,
        target_refresh: None,
    };
    let present = Presentation { submitted_id: 1, submit_qpc: 30_000, queued: 1, ..Default::default() };
    metrics.present(now, frame, present, 37_503, 1_000_000);
    assert!(metrics.fixed_grid(now).is_none());
    assert!(metrics.four_refresh_grid(now).is_some());
    assert!(metrics.four_refresh_grid(now + tick * 2).is_none());
    assert_eq!(metrics.value.displayed, 0);
    metrics.lose_scanout_samples();
    assert!(metrics.four_refresh_grid(now).is_none());
}

#[test]
fn fixed_grid_requires_stable_recent_samples_at_supported_refresh_rates() {
    let start = Instant::now();
    let frequency = 1_000_000;
    for (nominal, ticks) in [
        (60.0, 16_683_u64),
        (100.0, 10_000),
        (120.0, 8_342),
        (144.0, 6_944),
        (165.0, 6_061),
        (180.0, 5_556),
        (200.0, 5_000),
        (240.0, 4_167),
        (240.0, 4_171),
        (360.0, 2_778),
    ] {
        let mut metrics = Metrics::new();
        for index in 1..=4 {
            let qpc = ticks * u64::from(index);
            let now = start + Duration::from_micros(qpc);
            let sample = ScanoutSample {
                sync_qpc: qpc,
                observed_qpc: qpc,
                sync_refresh: index,
                present_refresh: index,
                ..ScanoutSample::default()
            };
            metrics.scanout(sample, now, qpc, frequency, nominal, false);
            assert_eq!(metrics.fixed_grid(now).is_some(), index == 4);
        }
        metrics.value.driver_vrr = Some(crate::gpu::VrrStatus {
            mode: None,
            supported: Some(true),
            possible: true,
            requested: true,
            active: true,
        });
        assert!(metrics.fixed_grid(start + Duration::from_micros(ticks * 4)).is_none());
        metrics.value.driver_vrr = None;
        let now = start + Duration::from_micros(ticks * 9);
        assert!(metrics.fixed_grid(now).is_none());
    }
}

#[test]
fn report_escapes_text_and_preserves_missing_and_precise_values() {
    let mut report = Snapshot {
        detail: "quote\" slash\\ line\n\t\u{7f} café".into(),
        display_fps: Some(59.94006),
        ..Default::default()
    };
    report.stages[Stage::Flow as usize] = Some([1.5, 2.125]);
    report.fallbacks.hit(crate::fallbacks::Reason::Timer);
    let json = report.json(&Default::default());
    assert!(json.contains(r#""capture_error": "quote\" slash\\ line\u000a\u0009\u007f café""#));
    assert!(json.contains(r#""display_fps": 59.940, "display_1_percent_low": null"#));
    assert!(json.contains(r#""optical_flow": [1.500, 2.125]"#));
    assert!(json.contains(r#""fallbacks": { "Timer": 1 }"#));
    assert!(json.contains(r#""sustained_fallbacks": {  }"#));
    assert!(!json.contains(r#""audio":"#));
}

#[test]
fn session_percentiles_reuse_scratch_without_leaking_previous_samples() {
    let mut history = Series::default();
    let mut scratch = vec![99.0; 32];
    assert_eq!(history.tails(&mut scratch), None);
    for ms in (1..=100).rev() {
        history.add(f64::from(ms));
    }
    assert_eq!(history.tails(&mut scratch), Some([50.0, 95.0, 99.0]));
    let mut short = Series::default();
    short.add(0.125);
    assert_eq!(short.tails(&mut scratch), Some([0.125; 3]));
}
