//! NVIDIA VFX frame generation. The render thread owns D3D12 copies and the
//! submission thread owns the SDK effect, its CUDA context and every SDK call.
use super::{Device, Gpu, Texture, last_error, status, wide};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char, c_void},
    mem::MaybeUninit,
    path::Path,
    ptr,
    rc::Rc,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::Foundation::HANDLE;

type Raw = *mut c_void;

#[repr(C)]
struct EffectApi {
    create: unsafe extern "C" fn(*const c_char, *mut Raw) -> i32,
    destroy: unsafe extern "C" fn(Raw),
    set_int: unsafe extern "C" fn(Raw, *const c_char, u32) -> i32,
    set_float: unsafe extern "C" fn(Raw, *const c_char, f32) -> i32,
    set_image: unsafe extern "C" fn(Raw, *const c_char, Raw) -> i32,
    set_stream: unsafe extern "C" fn(Raw, *const c_char, Raw) -> i32,
    load: unsafe extern "C" fn(Raw) -> i32,
    error_string: unsafe extern "C" fn(i32) -> *const c_char,
    stream: Raw,
    images: [Raw; 3],
}

unsafe extern "C" {
    fn hal_vfg_create(
        gpu: Raw,
        path: *const u16,
        width: u32,
        height: u32,
        quality: u32,
        hdr: u32,
        time_inference: u32,
    ) -> Raw;
    fn hal_vfg_destroy(interop: Raw);
    fn hal_vfg_enter(interop: Raw, api: *mut EffectApi) -> i32;
    fn hal_vfg_leave(interop: Raw);
    fn hal_vfg_sync(interop: Raw);
    fn hal_vfg_adapter_detail(interop: Raw) -> *const c_char;
    fn hal_vfg_prepare(interop: Raw, previous: u32, next: u32, previous_buffer: u32, copies: u32, ticket: u64) -> i32;
    fn hal_vfg_begin_run(interop: Raw, input_ticket: u64, output: u32) -> i32;
    fn hal_vfg_end_run(interop: Raw, ticket: u64, output: u32) -> i32;
    fn hal_vfg_fail(interop: Raw, ticket: u64);
    fn hal_vfg_done(interop: Raw, ticket: u64) -> i32;
    fn hal_vfg_ready_event(interop: Raw, ticket: u64) -> HANDLE;
    fn hal_vfg_collect(
        interop: Raw,
        output: u32,
        previous: u32,
        current: u32,
        phase: f32,
        slot: *mut u32,
        gpu_ms: *mut f32,
    ) -> i32;
    fn hal_vfg_run_effect(
        interop: Raw,
        effect: Raw,
        previous: u32,
        multiplier: u32,
        index: u32,
        grid: u32,
        reuse: u32,
        continues: u32,
        output: u32,
        reused: *mut u32,
    ) -> i32;
    fn hal_vfg_cache_error(interop: Raw) -> *const c_char;
}

impl EffectApi {
    fn check(&self, code: i32, operation: &str) -> Result<(), String> {
        if code == 0 {
            return Ok(());
        }
        let detail = unsafe { (self.error_string)(code) };
        let detail =
            if detail.is_null() { "Unknown".into() } else { unsafe { CStr::from_ptr(detail) }.to_string_lossy() };
        Err(format!("{operation} (NvCV {code}): {detail}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Position {
    Time(f32),
    Index { multiplier: u32, index: u32 },
    // Each pair of explicit timesteps needs its own cached CUDA graphs.
    Timed { index: u32, grid: u32 },
}

impl Position {
    fn select(t: f32, multiple: u32, indexed: bool) -> Result<Self, String> {
        if !(t > 0.0 && t < 1.0) {
            return Err("VFG requires a timestep strictly between its inputs".into());
        }
        if indexed && matches!(multiple, 2..=4) {
            let index = (t * multiple as f32).round() as u32;
            if multiple == 3 && (t == 3.0 / 8.0 || t == 5.0 / 8.0) {
                return Ok(Self::Timed { index, grid: 8 });
            }
            if multiple == 3 && (t == 0.5 || t == 0.75) {
                return Ok(Self::Timed { index: if t == 0.5 { 1 } else { 2 }, grid: 4 });
            }
            if index > 0 && index < multiple && (t - index as f32 / multiple as f32).abs() <= f32::EPSILON {
                return Ok(Self::Index { multiplier: multiple, index });
            }
        }
        Ok(Self::Time(t))
    }

    fn grid(self) -> u32 {
        if let Self::Timed { grid, .. } = self { grid } else { 0 }
    }

    fn phase(self) -> Option<(u32, u32)> {
        match self {
            Self::Index { multiplier, index } => Some((multiplier, index)),
            Self::Timed { index, .. } => Some((3, index)),
            Self::Time(_) => None,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct InputBindings {
    images: [Option<(u64, u32)>; 2],
    previous: usize,
}

impl InputBindings {
    fn prepare(self, a: (u64, u32), b: (u64, u32)) -> (Self, u32) {
        // Keep B resident when it becomes A in the next source pair.
        let previous =
            usize::from(self.images[1] == Some(a) || (self.images[0] == Some(b) && self.images[0] != Some(a)));
        let next = 1 - previous;
        let mask = u32::from(self.images[previous] != Some(a)) | (u32::from(self.images[next] != Some(b)) << 1);
        let mut updated = Self { previous, ..self };
        updated.images[previous] = Some(a);
        updated.images[next] = Some(b);
        (updated, mask)
    }
}

struct Job {
    ticket: u64,
    input_ticket: u64,
    output: u32,
    bind_pair: bool,
    continues: bool,
    previous: usize,
    position: Position,
    timestep: f32,
}

struct Run {
    indexed: bool,
    timed_cache: bool,
    features_reused: bool,
    spatial_reused: bool,
    fallback: Option<String>,
}

struct Effect {
    api: EffectApi,
    handle: Raw,
    multiplier: u32,
    index_available: bool,
    cached_pair: bool,
}

impl Effect {
    fn new(api: EffectApi, width: u32, height: u32, quality: u32, interop: Raw) -> Result<Self, String> {
        let mut handle = ptr::null_mut();
        api.check(unsafe { (api.create)(c"VideoFrameGeneration".as_ptr(), &mut handle) }, "Create NVIDIA VFG")?;
        let effect = Self { api, handle, multiplier: 0, index_available: true, cached_pair: false };
        let api = &effect.api;
        api.check(unsafe { (api.set_stream)(handle, c"CudaStream".as_ptr(), api.stream) }, "Bind VFG stream")?;
        effect.integer(c"InputWidth", width)?;
        effect.integer(c"InputHeight", height)?;
        effect.integer(c"Mode", quality)?;
        effect.integer(c"AutomaticShotChangeDetectionEnabled", 0)?;
        effect.bind(0)?;
        if let Err(error) = api.check(unsafe { (api.load)(handle) }, "Load NVIDIA VFG") {
            let detail = unsafe { CStr::from_ptr(hal_vfg_adapter_detail(interop)) }.to_string_lossy();
            return Err(if detail.is_empty() { error } else { format!("{error} ({detail})") });
        }
        effect.image(c"DstImage0", 2)?;
        effect.integer(c"FrameMultiplier", 0)?;
        Ok(effect)
    }

    fn integer(&self, name: &CStr, value: u32) -> Result<(), String> {
        self.api.check(unsafe { (self.api.set_int)(self.handle, name.as_ptr(), value) }, &name.to_string_lossy())
    }

    fn image(&self, name: &CStr, index: usize) -> Result<(), String> {
        self.api.check(
            unsafe { (self.api.set_image)(self.handle, name.as_ptr(), self.api.images[index]) },
            &name.to_string_lossy(),
        )
    }

    fn bind(&self, previous: usize) -> Result<(), String> {
        self.image(c"SrcImage0", previous)?;
        self.image(c"SrcImage1", 1 - previous)
    }

    fn mode(&mut self, multiplier: u32) -> Result<(), String> {
        // Setting FrameMultiplier resets both selectors, even if the value is unchanged.
        if self.multiplier != multiplier {
            self.integer(c"FrameMultiplier", multiplier)?;
            self.multiplier = multiplier;
        }
        Ok(())
    }

    fn execute(&mut self, interop: Raw, job: &Job) -> Result<Run, String> {
        if job.bind_pair {
            self.bind(job.previous)?;
        }
        let mut result =
            Run { indexed: false, timed_cache: false, features_reused: false, spatial_reused: false, fallback: None };
        if self.index_available
            && let Position::Index { multiplier, index } = job.position
        {
            match self.mode(multiplier).and_then(|()| self.integer(c"FrameIndex", index)) {
                Ok(()) => result.indexed = true,
                Err(error) => {
                    self.index_available = false;
                    result.fallback = Some(error);
                }
            }
        }
        if !result.indexed {
            self.mode(0)?;
            self.api.check(
                unsafe { (self.api.set_float)(self.handle, c"Timestep".as_ptr(), job.timestep) },
                "Set VFG timestep",
            )?;
        }
        status(unsafe { hal_vfg_begin_run(interop, job.input_ticket, job.output) })?;
        let grid = job.position.grid();
        let (factor, index) = job.position.phase().filter(|_| self.index_available).unwrap_or_default();
        let reuse = factor != 0 && self.cached_pair && !job.bind_pair;
        let mut reused = 0;
        status(unsafe {
            hal_vfg_run_effect(
                interop,
                self.handle,
                job.previous as u32,
                factor,
                index,
                grid,
                reuse.into(),
                job.continues.into(),
                job.output,
                &mut reused,
            )
        })?;
        result.features_reused = reused == 1;
        result.spatial_reused = reused == 2;
        let cache_failed = factor != 0 && !unsafe { CStr::from_ptr(hal_vfg_cache_error(interop)) }.is_empty();
        if cache_failed || (reuse && !result.features_reused) {
            result.fallback =
                Some(unsafe { CStr::from_ptr(hal_vfg_cache_error(interop)) }.to_string_lossy().into_owned());
            self.index_available = false;
        }
        self.cached_pair = factor != 0 && result.fallback.is_none();
        result.timed_cache = grid != 0 && self.cached_pair;
        status(unsafe { hal_vfg_end_run(interop, job.ticket, job.output) })?;
        Ok(result)
    }
}

impl Drop for Effect {
    fn drop(&mut self) {
        unsafe { (self.api.destroy)(self.handle) }
    }
}

struct Worker {
    jobs: Option<Sender<Vec<Job>>>,
    completed: Receiver<(u64, Result<Run, String>)>,
    thread: Option<JoinHandle<usize>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take()
            && let Ok(raw) = thread.join()
            && raw != 0
        {
            // D3D12 resource teardown runs on the render owner after the CUDA worker exits.
            unsafe { hal_vfg_destroy(raw as Raw) };
        }
    }
}

pub(crate) struct VfgLoad {
    size: [u32; 2],
    worker: Option<Worker>,
    ready: Receiver<Result<usize, String>>,
    gpu: Rc<Device>,
    quality: u32,
}

impl Gpu {
    pub fn load_vfg(&self, path: &Path, size: [u32; 2], quality: u32, hdr: bool, time_inference: bool) -> VfgLoad {
        let device = self.handle() as usize;
        let path = wide(path);
        let (startup, ready) = mpsc::channel();
        let (jobs, requests) = mpsc::channel::<Vec<Job>>();
        let (completed_tx, completed) = mpsc::channel();
        let thread = thread::spawn(move || {
            let [width, height] = size;
            let interop = unsafe {
                hal_vfg_create(device as Raw, path.as_ptr(), width, height, quality, hdr.into(), time_inference.into())
            };
            if interop.is_null() {
                let _ = startup.send(Err(last_error()));
                return 0;
            }
            let mut api = MaybeUninit::uninit();
            if let Err(e) = status(unsafe { hal_vfg_enter(interop, api.as_mut_ptr()) }) {
                let _ = startup.send(Err(e));
                return interop as usize;
            }
            match Effect::new(unsafe { api.assume_init() }, width, height, quality, interop) {
                Ok(mut effect) => {
                    if startup.send(Ok(interop as usize)).is_ok() {
                        'submit: for batch in requests {
                            let last = batch.last().unwrap().ticket;
                            for job in batch {
                                let result = effect.execute(interop, &job);
                                let failed = result.is_err();
                                let _ = completed_tx.send((job.ticket, result));
                                if failed {
                                    unsafe {
                                        hal_vfg_sync(interop);
                                        hal_vfg_fail(interop, last);
                                    }
                                    break 'submit;
                                }
                            }
                        }
                    }
                    unsafe { hal_vfg_sync(interop) };
                }
                Err(error) => {
                    let _ = startup.send(Err(error));
                }
            }
            unsafe { hal_vfg_leave(interop) };
            interop as usize
        });
        VfgLoad {
            size,
            worker: Some(Worker { jobs: Some(jobs), completed, thread: Some(thread) }),
            ready,
            gpu: self.0.clone(),
            quality,
        }
    }
}

impl VfgLoad {
    pub fn poll(&mut self) -> Option<Result<Vfg, String>> {
        self.worker.as_ref()?;
        let result = match self.ready.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("VFG worker stopped during initialization".into()),
        };
        let worker = self.worker.take()?;
        Some(result.map(|raw| Vfg {
            worker,
            gpu: self.gpu.clone(),
            interop: raw as Raw,
            quality: self.quality,
            size: self.size,
            indexed: Cell::new(false),
            bindings: Cell::default(),
            native_times: RefCell::default(),
            counter: Cell::new(0),
            batch_enabled: Cell::new(false),
            batch: Cell::new(None),
            pending: RefCell::default(),
            last: Cell::default(),
            fallback: RefCell::default(),
        }))
    }
}

#[derive(Clone, Copy)]
struct BufferedPair {
    first_ticket: u64,
    first_index: u32,
    multiplier: u32,
    grid: u32,
    next: u32,
}

struct Pending {
    // Keep both originals alive until the output has read their HUD layers.
    sources: Option<(Rc<Texture>, Rc<Texture>, f32)>,
    ticket: u64,
    output: u32,
    started: Instant,
    input_reused: bool,
    run: Option<Run>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct VfgSample {
    pub indexed: bool,
    pub timed_cache: bool,
    pub input_reused: bool,
    pub features_reused: bool,
    pub spatial_reused: bool,
    pub gpu_ms: f32,
}

#[derive(Default)]
struct NativeTimes {
    recent: [Duration; 8],
    next: usize,
}

impl NativeTimes {
    fn observe(&mut self, elapsed: Duration) {
        self.recent[self.next] = elapsed;
        self.next = (self.next + 1) % self.recent.len();
    }

    fn median(&self) -> Option<Duration> {
        if self.recent.last()?.is_zero() {
            return None;
        }
        let mut ordered = self.recent;
        ordered.sort_unstable();
        Some((ordered[3] + ordered[4]) / 2)
    }

    fn file_over_budget(&self, requested: u32, period: Duration) -> bool {
        requested >= 3
            && self.median().is_some_and(|median| median.saturating_mul(requested - 1) > period - period / 10)
    }
}

pub(crate) struct Vfg {
    // Drop the worker before its D3D12 device.
    worker: Worker,
    gpu: Rc<Device>,
    interop: Raw,
    pub size: [u32; 2],
    quality: u32,
    indexed: Cell<bool>,
    bindings: Cell<InputBindings>,
    native_times: RefCell<NativeTimes>,
    counter: Cell<u64>,
    batch_enabled: Cell<bool>,
    batch: Cell<Option<BufferedPair>>,
    pending: RefCell<Option<Pending>>,
    last: Cell<VfgSample>,
    fallback: RefCell<Option<String>>,
}

impl Vfg {
    pub fn batch_outputs(&self) {
        self.batch_enabled.set(true);
    }

    pub fn set_indexed(&self, enabled: bool) {
        let enabled = enabled && self.quality <= 2 && self.fallback.borrow().is_none();
        if self.indexed.replace(enabled) != enabled {
            self.bindings.set(InputBindings::default());
            self.batch.set(None);
            *self.native_times.borrow_mut() = NativeTimes::default();
        }
    }

    pub fn indexed(&self) -> bool {
        self.indexed.get()
    }
    pub fn native_file_over_budget(&self, requested: u32, period: Duration) -> bool {
        self.native_times.borrow().file_over_budget(requested, period)
    }

    pub fn first_phase_time(&self) -> Option<Duration> {
        if !self.batch_enabled.get() || !self.indexed.get() {
            return None;
        }
        self.native_times.borrow().median()
    }

    pub fn last_sample(&self) -> VfgSample {
        self.last.get()
    }
    pub fn index_error(&self) -> Option<String> {
        self.fallback.borrow().clone()
    }

    pub fn submit(
        &self,
        previous: &Rc<Texture>,
        current: &Rc<Texture>,
        previous_id: u64,
        current_id: u64,
        t: f32,
        multiplier: u32,
    ) -> Result<bool, String> {
        if self.pending.borrow().is_some() {
            return Ok(false);
        }
        let position = Position::select(t, multiplier, self.indexed.get())?;
        let old = self.bindings.get();
        let (bindings, copies) = old.prepare((previous_id, previous.slot), (current_id, current.slot));
        let bind_pair = copies != 0 || bindings.previous != old.previous;
        let grid = position.grid();
        let output = position.phase().map_or(0, |(_, index)| index - 1);
        if !bind_pair
            && let (Some((multiplier, index)), Some(mut batch)) = (position.phase(), self.batch.get())
            && batch.multiplier == multiplier
            && batch.grid == grid
            && index >= batch.next
        {
            let ticket = batch.first_ticket + u64::from(index - batch.first_index);
            batch.next = index + 1;
            self.batch.set((batch.next < multiplier).then_some(batch));
            self.expect_output(ticket, output, true, (previous.clone(), current.clone(), t));
            return Ok(true);
        }
        // New inputs or another fraction may reuse the same GPU storage.
        // Retire every outstanding writer, including phases skipped by the display.
        let prior = self.counter.get();
        if prior != 0 && unsafe { hal_vfg_done(self.interop, prior) } == 0 {
            return Ok(false);
        }
        let ticket = prior.checked_add(1).ok_or("VFG fence exhausted")?;
        let first_index = output + 1;
        let count = match position.phase() {
            Some((multiplier, _)) if self.batch_enabled.get() && bind_pair => multiplier - first_index,
            _ => 1,
        };
        let last = prior.checked_add(u64::from(count)).ok_or("VFG fence exhausted")?;
        if !status(unsafe {
            hal_vfg_prepare(self.interop, previous.slot, current.slot, bindings.previous as u32, copies, ticket)
        })? {
            return Ok(false);
        }
        let mut jobs = Vec::with_capacity(count as usize);
        let continues = bind_pair && old.images[1 - old.previous] == Some((previous_id, previous.slot));
        jobs.push(Job {
            ticket,
            input_ticket: ticket,
            output,
            bind_pair,
            continues,
            previous: bindings.previous,
            position,
            timestep: t,
        });
        for offset in 1..count {
            let index = first_index + offset;
            jobs.push(Job {
                ticket: ticket + u64::from(offset),
                input_ticket: 0,
                output: index - 1,
                bind_pair: false,
                continues: false,
                previous: bindings.previous,
                position: if grid != 0 {
                    Position::Timed { index, grid }
                } else {
                    Position::Index { multiplier, index }
                },
                timestep: match grid {
                    4 => 0.75,
                    8 => 5.0 / 8.0,
                    _ => index as f32 / multiplier as f32,
                },
            });
        }
        self.worker.jobs.as_ref().unwrap().send(jobs).map_err(|_| "VFG submission worker stopped")?;
        self.counter.set(last);
        self.bindings.set(bindings);
        self.batch.set((count > 1).then_some(BufferedPair {
            first_ticket: ticket,
            first_index,
            multiplier,
            grid,
            next: first_index + 1,
        }));
        self.expect_output(ticket, output, !bind_pair, (previous.clone(), current.clone(), t));
        Ok(true)
    }

    fn expect_output(&self, ticket: u64, output: u32, input_reused: bool, sources: (Rc<Texture>, Rc<Texture>, f32)) {
        self.pending.replace(Some(Pending {
            sources: Some(sources),
            ticket,
            output,
            started: Instant::now(),
            input_reused,
            run: None,
        }));
    }

    pub fn reset_history(&self) {
        self.discard();
        self.batch.set(None);
        self.bindings.set(InputBindings::default());
    }

    pub fn discard(&self) {
        if let Some(pending) = self.pending.borrow_mut().as_mut() {
            pending.sources = None;
        }
    }

    pub fn ready_event(&self) -> Option<HANDLE> {
        let ticket = self.pending.borrow().as_ref().map_or(self.counter.get(), |p| p.ticket);
        if ticket == 0 {
            return None;
        }
        let event = unsafe { hal_vfg_ready_event(self.interop, ticket) };
        (!event.is_invalid()).then_some(event)
    }

    pub fn collect(&self) -> Result<Option<(Texture, f64)>, String> {
        let mut state = self.pending.borrow_mut();
        let Some(pending) = state.as_mut() else { return Ok(None) };
        if unsafe { hal_vfg_done(self.interop, pending.ticket) } == 0 {
            return Ok(None);
        }
        if pending.run.is_none() {
            let run = loop {
                let (ticket, result) = match self.worker.completed.try_recv() {
                    Ok(message) => message,
                    Err(TryRecvError::Empty) => return Ok(None),
                    Err(TryRecvError::Disconnected) => return Err("VFG worker stopped before completion".into()),
                };
                let mut run = result?;
                if let Some(error) = run.fallback.take() {
                    self.fallback.replace(Some(error));
                    self.indexed.set(false);
                    self.batch.set(None);
                }
                if ticket == pending.ticket {
                    break run;
                }
                if ticket > pending.ticket {
                    return Err("VFG output ticket out of sequence".into());
                }
            };
            if !run.features_reused {
                // Expired work still consumed this interval on the device.
                self.native_times.borrow_mut().observe(pending.started.elapsed());
            }
            pending.run = Some(run);
        }
        let Some((previous, current, phase)) = &pending.sources else {
            *state = None;
            return Ok(None);
        };
        let mut slot = 0;
        let mut gpu_ms = 0.0;
        if !status(unsafe {
            hal_vfg_collect(self.interop, pending.output, previous.slot, current.slot, *phase, &mut slot, &mut gpu_ms)
        })? {
            return Ok(None);
        }
        let sample = VfgSample {
            indexed: pending.run.as_ref().unwrap().indexed,
            timed_cache: pending.run.as_ref().unwrap().timed_cache,
            input_reused: pending.input_reused,
            features_reused: pending.run.as_ref().unwrap().features_reused,
            spatial_reused: pending.run.as_ref().unwrap().spatial_reused,
            gpu_ms,
        };
        let image = Texture { device: self.gpu.clone(), slot };
        let started = pending.started;
        *state = None;
        self.last.set(sample);
        Ok(Some((image, started.elapsed().as_secs_f64() * 1000.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_index_preserves_fraction_and_effective_multiplier() {
        for m in [2, 3, 4] {
            for i in 1..m {
                let t = i as f32 / m as f32;
                assert_eq!(Position::select(t, m, true).unwrap(), Position::Index { multiplier: m, index: i });
                assert_eq!(Position::select(t, m, false).unwrap(), Position::Time(t));
            }
        }
        for (t, m) in [(0.5, 1), (2.0 / 3.0, 2), (0.3, 4)] {
            assert_eq!(Position::select(t, m, true).unwrap(), Position::Time(t));
        }
        for (t, index) in [(3.0 / 8.0, 1), (5.0 / 8.0, 2)] {
            assert_eq!(Position::select(t, 3, true).unwrap(), Position::Timed { index, grid: 8 });
            let quarter = if index == 1 { 0.5 } else { 0.75 };
            assert_eq!(Position::select(quarter, 3, true).unwrap(), Position::Timed { index, grid: 4 });
            assert_eq!(Position::select(t, 3, false).unwrap(), Position::Time(t));
            assert_eq!(Position::select(t, 4, true).unwrap(), Position::Time(t));
        }
        for t in [f32::NAN, 0.0, 1.0] {
            assert!(Position::select(t, 4, true).is_err());
        }
    }

    #[test]
    fn native_file_budget_recovers_and_ignores_an_isolated_slow_run() {
        let mut times = NativeTimes::default();
        let frame = Duration::from_millis(33);
        assert!(!times.file_over_budget(4, frame));
        for _ in 0..8 {
            times.observe(Duration::from_millis(21));
        }
        assert!(times.file_over_budget(4, frame));
        for _ in 0..7 {
            times.observe(Duration::from_millis(5));
        }
        assert!(!times.file_over_budget(4, frame));
        assert!(!times.file_over_budget(1, frame));
    }

    #[test]
    fn native_input_reuse_requires_the_same_frame_and_texture() {
        let a = (1, 8);
        let b = (2, 6);
        let c = (3, 8);
        let (ab, copied) = InputBindings::default().prepare(a, b);
        assert_eq!(copied, 3);
        assert_eq!(ab.prepare(a, b).1, 0);
        let (bc, copied) = ab.prepare(b, c);
        assert_eq!((bc.previous, copied), (1, 2));
        assert_eq!(bc.prepare(b, c).1, 0);
        assert_eq!(bc.prepare(b, (3, 9)).1, 2);
        assert_eq!(InputBindings::default().prepare(b, c).1, 3);
    }
}
