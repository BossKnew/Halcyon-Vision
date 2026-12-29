use crate::{
    audio::{Packet, SAMPLE_RATE, host_time},
    capture::Capabilities,
    capture_settings::CaptureMode,
    video::{BufferPool, CaptureFrame, Feed, PixelFormat, Rate, Signal, Transfer, VideoFormat},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum SimulationAudio {
    Silence,
    Tone,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Simulation {
    pub seconds: u32,
    pub width: u32,
    pub height: u32,
    pub pixel: PixelFormat,
    pub rate: Rate,
    pub transfer: Transfer,
    pub cycle_hdr: bool,
    pub jitter: bool,
    pub console_jitter: bool,
    pub console_burst: bool,
    pub counter: bool,
    pub pan: bool,
    pub content_fps: Option<u32>,
    pub still_range: Option<(u64, u64)>,
    pub audio: Option<SimulationAudio>,
}

impl Default for Simulation {
    fn default() -> Self {
        Self {
            seconds: 30,
            width: 3840,
            height: 2160,
            pixel: PixelFormat::Nv12,
            rate: Rate::FPS_60,
            transfer: Transfer::Sdr,
            cycle_hdr: false,
            jitter: false,
            console_jitter: false,
            console_burst: false,
            counter: false,
            pan: false,
            content_fps: None,
            still_range: None,
            audio: None,
        }
    }
}

pub(crate) struct Playback {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

// Equal mean rates, uneven console submissions, including a short burst.
pub(crate) fn console_span(rate: Rate, picture: u64) -> u64 {
    let spans =
        if rate.fps() > 100.0 { [3, 2, 4, 4, 2, 3, 2, 1, 4, 5, 3, 3] } else { [2, 1, 3, 3, 1, 2, 1, 1, 3, 3, 2, 2] };
    spans[picture as usize % spans.len()]
}

impl Playback {
    pub fn start(config: Simulation, feed: Arc<Feed>, audio: Option<SyncSender<Packet>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let worker = thread::spawn(move || {
            let pool = BufferPool::default();
            let mut format = VideoFormat {
                width: config.width,
                height: config.height,
                rate: config.rate,
                pixel: config.pixel,
                full_range: false,
                transfer: config.transfer,
            };
            if config.counter && (format.width != 3840 || format.height != 2160 || format.pixel != PixelFormat::Nv12) {
                feed.signal(Signal::Error, "The frame counter requires 4K NV12.".into());
                return;
            }
            let pan = config.pan.then(|| {
                (0..format.height).flat_map(|y| (0..format.width).map(move |x| pan_luma(x, y))).collect::<Vec<_>>()
            });
            let start = Instant::now();
            let audio_start = audio.as_ref().map_or(0.0, |_| host_time());
            let tone: [f32; (SAMPLE_RATE / 1000) as usize] = std::array::from_fn(|index| {
                (std::f32::consts::TAU * index as f32 / (SAMPLE_RATE / 1000) as f32).sin() * 0.03
            });
            let mut audio_frame = 0;
            let duration = Duration::from_secs(u64::from(config.seconds));
            let jitters = [2, 2, 3, 2, 2, 3, 2, 2, 2, 3, 2, 2];
            let mut next_real = 0;
            let mut real_index = 0_u64;
            let mut pixels = Arc::new(pool.buffer(format.byte_len()));
            for sequence in 0_u64.. {
                let pts = config.rate.time(sequence);
                if pts >= duration || cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let delay = (start + pts).saturating_duration_since(Instant::now());
                if !delay.is_zero() {
                    thread::park_timeout(delay);
                }
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let arrival = Instant::now();
                if let Some(audio) = &audio {
                    let next = (pts.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000) as u64;
                    if next > audio_frame {
                        let frames = if matches!(config.audio, Some(SimulationAudio::Tone)) {
                            (audio_frame..next).map(|frame| [tone[frame as usize % tone.len()]; 2]).collect()
                        } else {
                            vec![[0.0; 2]; (next - audio_frame) as usize]
                        };
                        let _ = audio.try_send(Packet {
                            time: audio_start + audio_frame as f64 / f64::from(SAMPLE_RATE),
                            rate: SAMPLE_RATE,
                            frames,
                            discontinuity: false,
                        });
                        audio_frame = next;
                    }
                }
                let (hold, source_tick) = match config.still_range {
                    Some((first, end)) if sequence >= end => (false, sequence - (end - first)),
                    Some((first, _)) if sequence >= first => (true, sequence),
                    _ => (false, sequence),
                };
                if config.cycle_hdr && config.pixel.ten_bit() {
                    let phase = ((pts.as_secs() * 4) / u64::from(config.seconds)).min(3) as usize;
                    let next = [Transfer::Sdr, Transfer::Pq, Transfer::Hlg, Transfer::Sdr][phase];
                    if next != format.transfer {
                        format.transfer = next;
                        next_real = source_tick;
                    }
                }
                if !hold && source_tick >= next_real {
                    let mut next = pool.buffer(format.byte_len());
                    if format.is_hdr() {
                        next.color.primaries = 9;
                        next.color.matrix = 4;
                    }
                    if config.counter {
                        crate::counter::render(&mut next.bytes, sequence);
                    } else if let Some(texture) = &pan {
                        draw_pan(&mut next.bytes, format, texture, real_index);
                    } else {
                        draw(&mut next.bytes, format, real_index);
                    }
                    pixels = Arc::new(next);
                    if let Some(trace) = &feed.trace {
                        trace.record("sim_picture", trace.instant(arrival), sequence, None, real_index);
                    }
                    next_real = if config.console_burst && matches!(real_index, 60 | 61) {
                        // Advance motion by one entire sampling period, then
                        // return to the normal 2- or 3-tick console cadence.
                        source_tick + if config.rate.fps() > 100.0 && real_index == 60 { 2 } else { 1 }
                    } else if config.console_jitter {
                        source_tick + console_span(config.rate, real_index)
                    } else if config.jitter {
                        source_tick + jitters[real_index as usize % jitters.len()]
                    } else if let Some(fps) = config.content_fps {
                        ((real_index + 1) * u64::from(config.rate.num))
                            .div_ceil(u64::from(config.rate.den) * u64::from(fps))
                    } else {
                        source_tick + if config.rate.fps() > 100.0 { 3 } else { 2 }
                    };
                    real_index += 1;
                }
                feed.push(CaptureFrame {
                    file_release: None,
                    format,
                    sequence,
                    pts,
                    arrival,
                    copy_time: arrival.elapsed(),
                    pixels: pixels.clone(),
                });
            }
            feed.signal(Signal::Lost, String::new());
        });
        Self { stop, worker: Some(worker) }
    }
}

pub(crate) fn capabilities() -> Capabilities {
    let mut modes = Vec::new();
    for rate in [Rate::FPS_60, Rate::FPS_5994, Rate::FPS_120, Rate::FPS_11988] {
        for pixel in PixelFormat::ALL {
            modes.push(CaptureMode { width: 1920, height: 1080, rate, pixel });
        }
        for pixel in [PixelFormat::Nv12, PixelFormat::Yuy2, PixelFormat::P010, PixelFormat::Y210] {
            modes.push(CaptureMode { width: 3840, height: 2160, rate, pixel });
        }
    }
    Capabilities { modes, embedded_audio: true }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

// A full-frame pan keeps every motion block busy. Generate the texture
// once so the benchmark measures GPU work instead of CPU noise generation.
pub(crate) fn pan_luma(x: u32, y: u32) -> u8 {
    let hash = |a: u32, b: u32| {
        let h = a.wrapping_mul(0x9e37_79b9).wrapping_add(b.wrapping_mul(0x85eb_ca6b));
        (h ^ (h >> 16)).wrapping_mul(0x7feb_352d)
    };
    32 + ((hash(x / 8, y / 8) >> 13) % 120) as u8 + ((hash(x / 26, y / 25) >> 9) % 70) as u8
}

fn draw_pan(bytes: &mut [u8], format: VideoFormat, texture: &[u8], frame: u64) {
    let width = format.width as usize;
    let height = format.height as usize;
    let (luma, chroma) = bytes.split_at_mut(width * height);
    chroma.fill(128);
    let dx = frame as usize * 54 % width;
    let dy = frame as usize * 14 % height;
    for (y, row) in luma.chunks_exact_mut(width).enumerate() {
        let start = (y + dy) % height * width;
        let line = &texture[start..start + width];
        row[..width - dx].copy_from_slice(&line[dx..]);
        row[width - dx..].copy_from_slice(&line[..dx]);
    }
}

pub(crate) fn draw(bytes: &mut [u8], format: VideoFormat, frame: u64) {
    let width = format.width as usize;
    let height = format.height as usize;
    let moving_width = width / 6;
    let moving_height = height / 5;
    let step = width / 240;
    let travel = width - moving_width - 24;
    let phase = frame as usize * step % (2 * travel);
    let x = 12 + phase.min(2 * travel - phase);
    let y = height / 3 + (frame as usize / 3 % (height / 9));
    let (background, foreground): (u8, u8) = if (frame / 360).is_multiple_of(2) { (40, 183) } else { (104, 220) };
    let checker = |col: usize, row: usize| {
        if (col / 24 + row / 24).is_multiple_of(2) { foreground - 40 } else { foreground }
    };
    let marker_level = |bit: usize| if frame & (1 << bit) != 0 { 220 } else { 80 };
    match format.pixel {
        PixelFormat::P010 => {
            // Packed Y and interleaved UV, left aligned in little-endian words.
            let (luma, chroma) = bytes.split_at_mut(width * height * 2);
            let dark = (((background as u16) * 4 + 1) << 6).to_le_bytes();
            luma.as_chunks_mut::<2>().0.fill(dark);
            chroma.as_chunks_mut::<2>().0.fill((512u16 << 6).to_le_bytes());
            for row in y..y + moving_height {
                let start = (row * width + x) * 2;
                for (col, word) in luma[start..start + 2 * moving_width].as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let level = foreground as u16 * 4 - (col % 256) as u16;
                    word.copy_from_slice(&(level << 6).to_le_bytes());
                }
            }
            for bit in 0..24 {
                let level = if frame & (1 << bit) != 0 { 883u16 } else { 321u16 };
                let offset = (width * 24 + 32 + bit) * 2;
                luma[offset..offset + 2].copy_from_slice(&(level << 6).to_le_bytes());
            }
        }
        PixelFormat::Nv12 => {
            let (luma, chroma) = bytes.split_at_mut(width * height);
            luma.fill(background);
            chroma.fill(128);
            for row in y..y + moving_height {
                let line = &mut luma[row * width + x..row * width + x + moving_width];
                for (index, level) in line.iter_mut().enumerate() {
                    *level = checker(index, row - y);
                }
            }
            for (bit, marker) in luma[width * 24 + 32..width * 24 + 56].iter_mut().enumerate() {
                *marker = marker_level(bit);
            }
        }
        PixelFormat::Y210 => {
            let packed = |value| {
                let [lo, hi] = ((u16::from(value) * 4 + 1) << 6).to_le_bytes();
                [lo, hi, 0, 128] // 512 in both chroma lanes
            };
            let pixels = bytes.as_chunks_mut::<4>().0;
            pixels.fill(packed(background));
            for row in y..y + moving_height {
                for col in x..x + moving_width {
                    pixels[row * width + col] = packed(checker(col - x, row - y));
                }
            }
            for bit in 0..24 {
                pixels[width * 24 + 32 + bit] = packed(marker_level(bit));
            }
        }
        PixelFormat::Yuy2 | PixelFormat::Uyvy => {
            let offset = usize::from(format.pixel == PixelFormat::Uyvy);
            let pair =
                if offset == 0 { [background, 128, background, 128] } else { [128, background, 128, background] };
            bytes.as_chunks_mut::<4>().0.fill(pair);
            for row in y..y + moving_height {
                for col in x..x + moving_width {
                    let level = checker(col - x, row - y);
                    bytes[(row * width + col) * 2 + offset] = level;
                }
            }
            for bit in 0..24 {
                bytes[(width * 24 + 32 + bit) * 2 + offset] = marker_level(bit);
            }
        }
        PixelFormat::Rgb24 | PixelFormat::Rgb32 | PixelFormat::Argb32 => {
            let stride = format.pixel.bytes_per_pixel();
            let color = [background, background, background, 255];
            for sample in bytes.chunks_exact_mut(stride) {
                sample.copy_from_slice(&color[..stride]);
            }
            for row in y..y + moving_height {
                for col in x..x + moving_width {
                    let level = checker(col - x, row - y);
                    let offset = (row * width + col) * stride;
                    bytes[offset..offset + 3].fill(level);
                }
            }
            for bit in 0..24 {
                let offset = (width * 24 + 32 + bit) * stride;
                bytes[offset..offset + 3].fill(marker_level(bit));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::{Change, compare};

    #[test]
    fn textured_pan_wraps_without_changing_chroma() {
        let format = VideoFormat {
            width: 96,
            height: 54,
            rate: Rate::FPS_60,
            pixel: PixelFormat::Nv12,
            full_range: false,
            transfer: Transfer::Sdr,
        };
        let texture: Vec<_> = (0..54).flat_map(|y| (0..96).map(move |x| pan_luma(x, y))).collect();
        let mut data = vec![0; format.byte_len()];
        draw_pan(&mut data, format, &texture, 5);
        for (i, value) in data[..texture.len()].iter().enumerate() {
            assert_eq!(*value, pan_luma((i as u32 % 96 + 270) % 96, (i as u32 / 96 + 70) % 54));
        }
        assert!(data[texture.len()..].iter().all(|v| *v == 128));
    }

    #[test]
    fn variable_cadence_keeps_each_new_image_at_both_transport_rates() {
        let pool = BufferPool::default();
        for rate in [Rate::FPS_60, Rate::FPS_5994] {
            for pixel in PixelFormat::ALL {
                let format = VideoFormat {
                    width: 320,
                    height: 180,
                    rate,
                    pixel,
                    full_range: false,
                    transfer: Default::default(),
                };
                for content in [24, 25, 30, 40, 50, 60] {
                    let mut kept = None;
                    let mut seen = 0;
                    for sequence in 0..120 {
                        let image = sequence * content * u64::from(rate.den) / u64::from(rate.num);
                        let mut pixels = pool.buffer(format.byte_len());
                        draw(&mut pixels.bytes, format, image);
                        let frame = CaptureFrame {
                            file_release: None,
                            format,
                            sequence,
                            pts: rate.time(sequence),
                            arrival: Instant::now(),
                            copy_time: Duration::ZERO,
                            pixels: Arc::new(pixels),
                        };
                        if kept.as_ref().is_none_or(|previous| {
                            compare(previous, &frame, rate.time(sequence.saturating_sub(1)), true) != Change::Repeat
                        }) {
                            kept = Some(frame);
                            seen += 1;
                        }
                    }
                    assert_eq!(seen, 119 * content * u64::from(rate.den) / u64::from(rate.num) + 1);
                }
            }
        }
    }
}
