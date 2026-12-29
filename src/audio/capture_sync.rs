use super::{SAMPLE_RATE, Stereo};
use std::collections::VecDeque;

const FRAMES_PER_MS: usize = SAMPLE_RATE as usize / 1000;
const MIN_SHIFT: usize = FRAMES_PER_MS;
const MAX_SHIFT: usize = 13 * FRAMES_PER_MS;
const OVERLAP: usize = 4 * FRAMES_PER_MS;
const MATCH_STRIDE: usize = 4;
const MAX_CORRECTION_RATE: f64 = 0.025;
const MAX_MATCH_ERROR: f32 = 0.02;

#[derive(Default)]
pub(super) struct CaptureSync {
    correction: f64,
}

pub(super) struct Splice {
    pub(super) shift: f64,
    pub(super) fade: usize,
}

impl CaptureSync {
    pub(super) fn splice(
        &mut self,
        samples: &VecDeque<Stereo>,
        cursor: f64,
        target: f64,
        step: f64,
        output: usize,
    ) -> Option<Splice> {
        let readable = ((samples.len() - 1) as f64 - cursor) / step;
        let fade = OVERLAP.min(output).min(readable.ceil() as usize);
        if fade < 2 {
            return None;
        }

        // Preserve the sample rate between joins. Accumulate timing correction until
        // a short overlap can move the playhead without a sudden waveform change.
        let error = (target - cursor) / step;
        if self.correction.signum() != error.signum() {
            self.correction = 0.0;
        }
        let rate = (error / f64::from(SAMPLE_RATE) * 3.0).clamp(-MAX_CORRECTION_RATE, MAX_CORRECTION_RATE);
        self.correction = (self.correction + rate * output as f64).clamp(-(MAX_SHIFT as f64), MAX_SHIFT as f64);

        let spare = readable - output as f64;
        let rewind = (cursor / step) as usize;
        let (first, last, direction, required) = if spare < 0.0 {
            // A late packet can leave too little PCM for a full output buffer. Find
            // an earlier overlapping segment while the old playhead is still readable.
            self.correction = 0.0;
            let first = (-spare).ceil() as usize;
            (first, rewind.min(MAX_SHIFT), -1.0, true)
        } else {
            let direction = error.signum();
            let limit = self.correction.abs().min(error.abs()) as usize;
            let room = if direction > 0.0 { spare as usize } else { rewind };
            let last = room.min(limit);
            let required = limit == MAX_SHIFT;
            let first = if required { MIN_SHIFT.max(last / 2) } else { MIN_SHIFT };
            (first, last, direction, required)
        };
        if first > last {
            return None;
        }

        let shifts = (first..=last).map(|n| n as f64 * direction);
        let (shift, mismatch) = matching_shift(samples, cursor, step, fade, shifts, spare < 0.0);
        if !mismatch.is_finite() || (!required && mismatch > MAX_MATCH_ERROR) {
            return None;
        }
        if spare >= 0.0 {
            self.correction -= shift;
        }
        Some(Splice { shift: shift * step, fade })
    }
}

// Compare the two stereo segments over the crossfade window. Normalizing by
// their combined energy gives the same criterion for loud and quiet material.
fn matching_shift(
    samples: &VecDeque<Stereo>,
    cursor: f64,
    step: f64,
    fade: usize,
    shifts: impl Iterator<Item = f64>,
    prefer_shortest: bool,
) -> (f64, f32) {
    let mut reference = [[0.0; 2]; OVERLAP.div_ceil(MATCH_STRIDE)];
    let reference = &mut reference[..fade.div_ceil(MATCH_STRIDE)];
    let stride = step * MATCH_STRIDE as f64;
    for (index, sample) in reference.iter_mut().enumerate() {
        *sample = interpolate(samples, cursor + stride * index as f64);
    }

    let mut best = (0.0, f32::INFINITY);
    for shift in shifts {
        let start = cursor + shift * step;
        let (mut difference, mut energy) = (0.0, 0.0);
        for (index, &[left, right]) in reference.iter().enumerate() {
            let [other_left, other_right] = interpolate(samples, start + stride * index as f64);
            difference += (left - other_left).powi(2) + (right - other_right).powi(2);
            energy += left * left + right * right + other_left * other_left + other_right * other_right;
        }
        let mismatch = difference / energy.max(1e-7);
        if prefer_shortest && mismatch <= MAX_MATCH_ERROR {
            return (shift, mismatch);
        }
        if mismatch <= best.1 {
            best = (shift, mismatch);
        }
    }
    best
}

pub(super) fn interpolate(samples: &VecDeque<Stereo>, position: f64) -> Stereo {
    let index = position as usize;
    let fraction = (position - index as f64) as f32;
    let (first, second) = (samples[index], samples[(index + 1).min(samples.len() - 1)]);
    [first[0] + (second[0] - first[0]) * fraction, first[1] + (second[1] - first[1]) * fraction]
}
