use super::*;
use crate::settings::DedupMode;
use crate::video::{BufferPool, Feed, PixelFormat, Rate, VideoFormat};
use std::sync::Arc;

fn frame(rate: Rate, sequence: u64, id: u64, start: Instant) -> CaptureFrame {
    let format = VideoFormat {
        width: 16,
        height: 16,
        rate,
        pixel: PixelFormat::Nv12,
        transfer: Default::default(),
        full_range: false,
    };
    let mut pixels = BufferPool::default().buffer(format.byte_len());
    // Distinct buffers, including on repeats. Encode the picture ID outside
    // the sparse cut grid so the normal full-image comparison has to run.
    pixels.bytes[..8].copy_from_slice(&id.to_le_bytes());
    pixels.bytes[12] = if id % 2 == 0 { 80 } else { 140 };
    let pts = rate.time(sequence);
    CaptureFrame {
        format,
        sequence,
        pts,
        arrival: start + pts,
        file_release: None,
        copy_time: Duration::ZERO,
        pixels: Arc::new(pixels),
    }
}

fn id(frame: &CaptureFrame) -> u64 {
    u64::from_le_bytes(frame.pixels.bytes[..8].try_into().unwrap())
}

#[derive(Default)]
struct Run {
    images: Vec<u64>,
    captures: Vec<u64>,
    callbacks: Vec<u64>,
    clocks: Vec<Duration>,
    stats: SamplingStats,
}

fn replay(rate: Rate, ids: &[u64], ready: impl Fn(u64) -> bool) -> Run {
    let stride = if rate.fps() < 100. { 2 } else { 3 };
    let start = Instant::now();
    let mut sampler = FixedRate::default();
    let mut profile = NoiseProfile::default();
    let mut run = Run::default();
    for (n, &picture) in ids.iter().enumerate() {
        let input = frame(rate, n as u64, picture, start);
        let decision = sampler.select(&input, stride, 0, &mut profile, ready(n as u64));
        run.stats.add(decision.stats);
        if decision.stats.picked == 0 {
            continue;
        }
        let chosen = decision.saved.as_ref().unwrap_or(&input);
        assert_eq!(chosen.pts, rate.time(chosen.sequence));
        assert_eq!(chosen.arrival, start + chosen.pts);
        assert!(chosen.sequence <= input.sequence);
        assert_eq!(decision.time.arrival, input.arrival);
        run.images.push(id(chosen));
        run.captures.push(chosen.sequence);
        run.callbacks.push(input.sequence);
        run.clocks.push(decision.time.pts);
    }
    assert!(run.captures.windows(2).all(|p| p[0] < p[1]));
    assert!(run.clocks.windows(2).all(|p| p[0] < p[1]));
    run
}

fn expand(spans: &[u64], count: u64) -> Vec<u64> {
    (0..count).flat_map(|id| std::iter::repeat_n(id, spans[id as usize % spans.len()] as usize)).collect()
}

#[test]
fn stable_sampling_has_no_wait_and_uses_a_rational_clock() {
    for rate in [Rate::FPS_60, Rate::FPS_5994, Rate::FPS_120, Rate::FPS_11988] {
        let stride = if rate.fps() < 100. { 2 } else { 3 };
        let ids = expand(&[stride], 12000 / stride);
        let run = replay(rate, &ids, |_| false);
        assert_eq!(run.images.len(), 12000 / stride as usize);
        assert_eq!(run.stats.deferred, 0);
        assert_eq!(run.stats.overflow, 0);
        for i in 0..run.images.len() {
            let tick = i as u64 * stride;
            assert_eq!((run.captures[i], run.callbacks[i], run.clocks[i]), (tick, tick, rate.time(tick)));
        }
    }
}

#[test]
fn one_tick_pictures_survive_busy_and_idle_displays() {
    for (rate, input) in [
        (Rate::FPS_60, "ABCCCC"),
        (Rate::FPS_60, "AAABCCCD"),
        (Rate::FPS_120, "AABCCCCCC"),
        (Rate::FPS_120, "AAAABCCCC"),
    ] {
        let ids: Vec<_> = input.as_bytes().iter().map(|&b| u64::from(b - b'A')).collect();
        let expected: Vec<_> = (0..=*ids.last().unwrap()).collect();
        for ready in [false, true] {
            let run = replay(rate, &ids, |_| ready);
            assert_eq!(run.images, expected, "{input} ready {ready}");
            assert_eq!(run.captures[1], input.find('B').unwrap() as u64);
            if matches!(input, "ABCCCC" | "AABCCCCCC") {
                if ready {
                    assert_eq!(run.callbacks[1], run.captures[1]);
                } else {
                    assert_eq!(run.stats.saved, 1);
                }
            }
        }
    }
}

#[test]
fn opening_an_early_slot_preserves_the_short_candidate_and_its_successor() {
    for (rate, blocked_tick, ids) in
        [(Rate::FPS_120, 1, &[0, 1, 2, 2, 2, 2, 2, 2, 2][..]), (Rate::FPS_60, 2, &[0, 1, 2, 3, 3, 3, 3, 3][..])]
    {
        let run = replay(rate, ids, |n| n != blocked_tick);
        assert!(run.images.iter().copied().eq(0..=*ids.last().unwrap()));
        assert_eq!(run.captures[blocked_tick as usize], blocked_tick);
        assert_eq!(run.callbacks[blocked_tick as usize], blocked_tick + 1);
        assert_eq!(run.stats.saved, 1);
        assert_eq!(run.stats.overflow, 0);
    }
}

#[test]
fn console_jitter_keeps_numbered_frames_and_bounds_backlog() {
    for rate in [Rate::FPS_60, Rate::FPS_5994, Rate::FPS_120, Rate::FPS_11988] {
        let stride = if rate.fps() < 100. { 2 } else { 3 };
        let mixed: Vec<_> = (0..12).map(|i| crate::simulation::console_span(rate, i)).collect();
        for spans in [&[stride - 1, stride + 1][..], &[stride + 1, stride - 1], &mixed] {
            let ids = expand(spans, 1200);
            let fixed_loss =
                1200 - ids.iter().step_by(stride as usize).collect::<std::collections::BTreeSet<_>>().len();
            for kind in 0..3 {
                let run = replay(rate, &ids, |n| kind == 0 || (kind == 1 && n % 5 != 0));
                eprintln!(
                    "{} Hz {spans:?} ready={kind} fixed-missing={fixed_loss} kept={} {:?}",
                    rate.fps(),
                    run.images.len(),
                    run.stats
                );
                assert_eq!(run.images.len(), 1200);
                assert!(run.images.iter().copied().eq(0..1200));
                assert_eq!(run.stats.overflow, 0);
                assert!(run.callbacks.iter().zip(&run.captures).all(|(&a, &b)| a - b <= stride));
            }
        }
    }
}

#[test]
fn short_bursts_and_persistent_phase_changes_recover() {
    for rate in [Rate::FPS_120, Rate::FPS_11988] {
        for spans in [[1, 5], [5, 1]] {
            let mut ids = expand(&spans, 1200);
            ids.extend([1199; 3]);
            for ready in [true, false] {
                let run = replay(rate, &ids, |_| ready);
                assert!(run.images.iter().copied().eq(0..1200), "{spans:?} {ready} {:?}", run.stats);
                assert_eq!(run.stats.overflow, 0);
                assert!(run.callbacks.iter().zip(&run.captures).all(|(&a, &b)| a - b <= 3));
            }
        }
    }
    for rate in [Rate::FPS_60, Rate::FPS_5994, Rate::FPS_120, Rate::FPS_11988] {
        let stride = if rate.fps() < 100. { 2 } else { 3 };
        for initial in [stride - 1, stride + 1] {
            let mut ids = vec![0; initial];
            ids.extend(expand(&[stride as u64], 240).into_iter().map(|n| n + 1));
            let run = replay(rate, &ids, |_| true);
            assert_eq!(run.stats.adjustments, 1);
            assert!(run.images.iter().copied().eq(0..241));
            for (&tick, &clock) in run.captures.iter().zip(&run.clocks).skip(4) {
                assert_eq!(clock, rate.time(tick));
            }
        }
    }
}

#[test]
fn a_short_burst_cannot_leave_every_later_picture_waiting_in_the_sampler() {
    for rate in [Rate::FPS_60, Rate::FPS_5994, Rate::FPS_120, Rate::FPS_11988] {
        let stride = if rate.fps() < 100. { 2 } else { 3 };
        // Two short intervals advance the source by a full sampling period.
        // Once regular motion returns, recover even with no early display permit.
        let mut ids = expand(&[stride], 12);
        ids.extend(std::iter::repeat_n(12, stride as usize - 1));
        ids.push(13);
        ids.extend(expand(&[stride], 90).into_iter().map(|id| id + 14));
        for ready in [false, true] {
            let run = replay(rate, &ids, |_| ready);
            assert!(run.images.iter().copied().eq(0..104), "{rate:?} {ready} {:?}", run.stats);
            assert_eq!(run.stats.overflow, 0);
            assert_eq!(run.stats.adjustments, stride);
            for i in 32..run.images.len() {
                assert_eq!(run.callbacks[i], run.captures[i]);
                assert_eq!(run.clocks[i], rate.time(run.captures[i]));
            }
        }
    }
}

#[test]
fn slower_games_and_over_capacity_inputs_do_not_create_a_backlog() {
    for fps in [20, 24, 26, 28, 29, 30, 60] {
        let ids: Vec<_> = (0..600).map(|tick| tick * fps / 60).collect();
        let run = replay(Rate::FPS_60, &ids, |_| true);
        assert_eq!(run.images.len() as u64, fps.min(30) * 10, "{fps} fps");
        if fps <= 30 {
            assert!(run.images.iter().copied().eq(0..fps * 10));
        }
    }
    for rate in [Rate::FPS_60, Rate::FPS_120] {
        let run = replay(rate, &(0..1200).collect::<Vec<_>>(), |_| true);
        assert_eq!(run.images.len(), if rate == Rate::FPS_60 { 600 } else { 400 });
        assert!(run.stats.overflow > 0);
        assert!(run.images.windows(2).all(|v| v[0] < v[1]));
        assert!(run.images.last().unwrap() >= &1197);
    }
}

#[test]
fn mailbox_preserves_distinct_runs_folds_aliases_and_resets() {
    let start = Instant::now();
    for (rate, mode, stride) in [(Rate::FPS_60, DedupMode::HalfRate, 2), (Rate::FPS_120, DedupMode::ThirdRate, 3)] {
        let feed = Feed::new(None);
        feed.set_dedup(mode);
        let take = || feed.take::<()>(None::<fn(&CaptureFrame, u8) -> ((), bool)>).0;
        feed.push(frame(rate, 0, 1, start));
        let next = frame(rate, 1, 2, start);
        for n in 1..=stride {
            feed.push(CaptureFrame { sequence: n, pts: rate.time(n), ..next.clone() });
        }
        let first = take();
        assert_eq!((first.frame.unwrap().sequence, first.replaced), (0, 0));
        let second = take();
        assert_eq!((second.frame.unwrap().sequence, second.folded), (1, (stride - 1) as u8));
        assert!(take().frame.is_none());
        for n in 5..8 {
            feed.push(frame(rate, n, n, start));
        }
        let latest = take();
        assert_eq!((latest.replaced, latest.frame.unwrap().sequence), (1, 6));
        feed.discontinuity();
        let empty = take();
        assert!(empty.discontinuity && empty.frame.is_none());
    }
}

#[test]
fn cuts_resets_missing_ticks_and_static_recovery() {
    let start = Instant::now();
    for (rate, stride) in [(Rate::FPS_60, 2), (Rate::FPS_120, 3)] {
        let mut sampler = FixedRate::default();
        let mut noise = NoiseProfile::default();
        let mut take = |f: CaptureFrame| sampler.select(&f, stride, 0, &mut noise, false);
        take(frame(rate, 0, 0, start));
        let pending = take(frame(rate, 1, 1, start));
        assert_eq!(pending.change, Change::GridSkip);
        let mut cut = frame(rate, 2, 2, start);
        Arc::get_mut(&mut cut.pixels).unwrap().bytes.fill(230);
        let decision = take(cut);
        assert!(decision.change == Change::Cut && decision.saved.is_none());
        assert_eq!(take(frame(rate, 0, 3, start)).change, Change::Cut);
        let mut late = frame(rate, 1, 3, start);
        late.pts = rate.time(2);
        assert_eq!(take(late).stats.missing, 1);
        let mut jitter = frame(rate, 2, 3, start);
        jitter.pts = rate.time(3) + rate.period() / 8;
        assert_eq!(take(jitter).stats.pts_jitter, 1);
        assert_eq!(take(frame(rate, 3, 4, start)).change, Change::Cut);
        let mut holds = 0;
        for i in 4..46 {
            holds += take(frame(rate, i, 4, start)).stats.holds;
        }
        assert!(holds > 0);
        assert_eq!(take(frame(rate, 46, 5, start)).change, Change::Resume);
        assert_eq!(take(frame(rate, 70, 6, start)).change, Change::Cut);
    }
}
