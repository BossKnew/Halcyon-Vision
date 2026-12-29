use crate::audio::{qpc_frequency, qpc_now};
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

// Retain three minutes of 4K 4x diagnostics, including individual scanouts.
// Only trace sessions allocate the buffer.
const EVENT_LIMIT: usize = 524_288;

struct Event {
    stage: &'static str,
    qpc: u64,
    frame: u64,
    other: Option<u64>,
    value: u64,
}

pub(crate) struct LatencyTrace {
    pub frequency: u64,
    events: Mutex<Vec<Event>>,
    overflow: std::sync::atomic::AtomicU64,
}

impl LatencyTrace {
    pub fn new() -> Self {
        Self { frequency: qpc_frequency(), events: Mutex::new(Vec::with_capacity(EVENT_LIMIT)), overflow: 0.into() }
    }

    pub fn ticks(&self, interval: Duration) -> u64 {
        (interval.as_nanos() * u128::from(self.frequency) / 1_000_000_000) as u64
    }

    pub fn instant(&self, instant: Instant) -> u64 {
        let now = Instant::now();
        let qpc = qpc_now();
        // Generation deadlines can be in the future. elapsed() would clamp
        // those to zero and make every generation look late in the trace.
        if instant >= now {
            qpc.saturating_add(self.ticks(instant - now))
        } else {
            qpc.saturating_sub(self.ticks(now - instant))
        }
    }

    pub fn record(&self, stage: &'static str, qpc: u64, frame: u64, other: Option<u64>, value: u64) {
        let mut events = self.events.lock().unwrap();
        if events.len() < EVENT_LIMIT {
            events.push(Event { stage, qpc, frame, other, value });
        } else {
            self.overflow.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        crate::storage::write_output(path, |file| self.write_to(file))
    }

    fn write_to(&self, file: &mut File) -> io::Result<()> {
        let events = self.events.lock().unwrap();
        let mut ordered: Vec<_> = events.iter().collect();
        ordered.sort_by_key(|event| event.qpc);
        let mut output = BufWriter::new(file);
        let (pid, hz) = (std::process::id(), self.frequency);
        writeln!(output, "pid,qpc_frequency,qpc,event,frame,related,value")?;
        for event in ordered {
            let (qpc, stage, frame, value) = (event.qpc, event.stage, event.frame, event.value);
            if let Some(other) = event.other {
                writeln!(output, "{pid},{hz},{qpc},{stage},{frame},{other},{value}")?;
            } else {
                writeln!(output, "{pid},{hz},{qpc},{stage},{frame},,{value}")?;
            }
        }
        let overflow = self.overflow.load(std::sync::atomic::Ordering::Relaxed);
        if overflow != 0 {
            writeln!(output, "{pid},{hz},{},trace_overflow,0,,{overflow}", qpc_now())?;
        }
        output.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_preserves_future_deadlines_and_past_arrivals() {
        let trace = LatencyTrace::new();
        let start = Instant::now();
        let delta = Duration::from_secs(1);
        let before = trace.instant(start - delta);
        let after = trace.instant(start + delta);
        assert!(after.abs_diff(before + 2 * trace.frequency) < trace.frequency / 100);
    }
}
