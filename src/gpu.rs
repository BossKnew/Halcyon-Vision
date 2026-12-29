use crate::{
    settings::{
        DisplaySync, FlowSettings, NrModel, NrPreset, NrTuning, ReflexMode, Upscaler, VideoEnhancement, VsrModel,
        WhiteBalance,
    },
    video::CaptureFrame,
    wide,
};
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    path::Path,
    ptr::NonNull,
    rc::Rc,
    time::Duration,
};
use windows::Win32::Foundation::{HANDLE, HWND};

#[cfg(test)]
use std::thread;

mod memc;
pub(crate) use memc::Memc;
mod vfg;
pub(crate) use vfg::{Vfg, VfgLoad};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FlowUsage {
    pub searches: u64,
    pub nr_inputs: u64,
    pub xess_inputs: u64,
    pub xess_cached_inputs: u64,
    pub overlay_draws: u64,
    pub contexts: u64,
    pub reference_primes: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AdapterInfo {
    key: u64,
    luid: u64,
    dedicated: u64,
    vendor: u32,
    uma: u32,
    name: [u16; 128],
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Adapter {
    pub key: u64,
    pub luid: u64,
    pub name: String,
    pub vendor: u32,
}

impl Adapter {
    pub fn nvidia(&self) -> bool {
        self.vendor == 0x10de
    }
}

pub(crate) fn codec_info(luid: u64) -> (u32, u32, u32) {
    let (mut vendor, mut index) = (0, 0);
    let decoders = unsafe { hal_gpu_codec_info(luid, &mut vendor, &mut index) };
    (vendor, index, decoders)
}

pub(crate) fn adapters() -> Vec<Adapter> {
    let mut raw = [std::mem::MaybeUninit::<AdapterInfo>::uninit(); 64];
    let count = unsafe { hal_gpu_adapters(raw.as_mut_ptr().cast(), raw.len() as u32) };
    let mut entries: Vec<_> = raw[..count as usize]
        .iter()
        .map(|entry| {
            // The native enumerator writes exactly count complete records.
            let info = unsafe { entry.assume_init_ref() };
            let mut name = String::from_utf16_lossy(info.name.split(|c| *c == 0).next().unwrap_or_default());
            if info.uma != 0 {
                name.push_str("  ·  UMA");
            } else if info.dedicated > 0 {
                name.push_str(&format!("  ·  {:.1} GiB", info.dedicated as f64 / 1073741824.0));
            }
            Adapter { name, luid: info.luid, key: info.key, vendor: info.vendor }
        })
        .collect();
    for i in 0..entries.len() {
        if entries.iter().enumerate().any(|(j, other)| j != i && other.name == entries[i].name) {
            let name = entries[i].name.clone();
            for (j, item) in entries.iter_mut().enumerate().filter(|(_, a)| a.name == name) {
                item.name.push_str(&format!("  ·  #{}", j + 1));
            }
        }
    }
    entries
}

#[cfg(test)]
unsafe extern "C" {
    fn hal_gpu_read_row(device: *mut c_void, slot: u32, row: u32, output: *mut u8) -> i32;
    fn hal_gpu_read_surface(gpu: *mut c_void, slot: u32, generation: u32, bytes: *mut u8, length: usize) -> i32;
}

#[cfg(test)]
fn adapter_options() -> (u32, bool) {
    options_for(0)
}

pub(crate) fn options_for(luid: u64) -> (u32, bool) {
    let mut prefer_vfg = 0;
    let editions = unsafe { hal_adapter_options(luid, &mut prefer_vfg) };
    (editions, prefer_vfg != 0)
}

// Layout shared with the video2dlssnr forwarder's NrModelParams.
#[repr(C)]
struct NrModelParams {
    preset: u32,
    intensity: f32,
    style: u32,
    local_structure: f32,
    local_tone: f32,
    skin_structure: f32,
    auto_mask: u32,
    ui_correction: u32,
}

impl NrModelParams {
    fn new(preset: NrPreset, tuning: NrTuning) -> Self {
        let fraction = |value: i32| value as f32 / 100.0;
        Self {
            preset: preset as u32,
            style: tuning.style as u32,
            intensity: fraction(tuning.intensity),
            local_tone: fraction(tuning.local_tone),
            local_structure: fraction(tuning.local_structure),
            skin_structure: if tuning.auto_skin_mask { fraction(tuning.skin_structure) } else { -1.0 },
            auto_mask: tuning.auto_skin_mask.into(),
            ui_correction: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub(crate) struct Presentation {
    pub submit_qpc: u64,
    pub submitted_id: u32,
    pub generated: u32,
    pub queued: u32,
    pub video_effects: u32,
    pub sync: DisplaySync,
    pub interval: u32,
    pub flags: u32,
    pub present_ticks: u64,
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub(crate) struct ScanoutSample {
    pub sync_qpc: u64,
    pub observed_qpc: u64,
    pub present_id: u32,
    pub present_refresh: u32,
    pub sync_refresh: u32,
}

#[repr(C)]
pub(crate) struct ScanoutBatch {
    pub samples: [ScanoutSample; 64],
    pub max_gap_qpc: u64,
    pub count: u32,
    pub overrun: u32,
    pub disjoint: u32,
    pub composition: i32,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct PreparedPresent {
    fence: u64,
    buffer: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewDraw {
    Separate,
    Combined,
    CombinedWithTrace,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum ReflexState {
    #[default]
    Bypassed = 0,
    Provider = 1,
    Unavailable = 2,
    Off = 3,
    On = 4,
    Error = 5,
    Stalled = 6,
}

impl ReflexState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bypassed => "bypassed",
            Self::Provider => "frame_generation",
            Self::Unavailable => "unavailable",
            Self::Off => "off",
            Self::On => "on",
            Self::Error => "driver_error",
            Self::Stalled => "sleep_over_budget",
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct ReflexDetails {
    pub sleeps: u64,
    pub presents: u64,
    pub reported_frame: u64,
    pub os_queue_us: u64,
    pub gpu_render_us: u64,
    state: u32,
    pub driver_enabled: i32,
    pub driver_sleep: i32,
    pub status: i32,
}

impl Default for ReflexDetails {
    fn default() -> Self {
        Self {
            sleeps: 0,
            presents: 0,
            reported_frame: 0,
            os_queue_us: 0,
            gpu_render_us: 0,
            state: ReflexState::Bypassed as u32,
            driver_enabled: -1,
            driver_sleep: -1,
            status: 0,
        }
    }
}

impl ReflexDetails {
    pub fn state(self) -> ReflexState {
        match self.state {
            0 => ReflexState::Bypassed,
            1 => ReflexState::Provider,
            2 => ReflexState::Unavailable,
            3 => ReflexState::Off,
            4 => ReflexState::On,
            6 => ReflexState::Stalled,
            _ => ReflexState::Error,
        }
    }
}

#[repr(u32)]
enum ReflexMarker {
    SampleEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
}

pub(crate) const VSR: u32 = 1;
pub(crate) const HDR: u32 = 2;
pub(crate) const SPATIAL: u32 = 4;
pub(crate) const SPATIAL_UPSCALE: u32 = 8;

#[repr(C)]
struct VideoControls {
    vsr_quality: u32,
    vsr_model: VsrModel,
    hdr: u32,
    peak: u32,
    middle_gray: u32,
    contrast: u32,
    saturation: u32,
    upscaler: Upscaler,
    ngu_mode: u32,
    ngu_quality: u32,
    ngu_precision: u32,
    sharpness: u32,
}

unsafe extern "C" {
    fn hal_gpu_adapter_id(gpu: *mut c_void) -> u64;
    fn hal_gpu_adapters(output: *mut AdapterInfo, capacity: u32) -> u32;
    fn hal_gpu_codec_info(luid: u64, vendor: *mut u32, index: *mut u32) -> u32;
    fn hal_gpu_create(window: *mut c_void, luid: u64) -> *mut c_void;
    fn hal_gpu_destroy(gpu: *mut c_void);
    fn hal_gpu_error() -> *const c_char;
    fn hal_gpu_format(gpu: *mut c_void, width: u32, height: u32, transfer: u32) -> i32;
    fn hal_gpu_resize(gpu: *mut c_void, width: u32, height: u32) -> i32;
    fn hal_gpu_prepare_capture_balance(gpu: *mut c_void, mode: u32) -> i32;
    fn hal_gpu_decode_device(gpu: *mut c_void) -> *mut c_void;
    fn hal_gpu_pool(gpu: *mut c_void, slots: u32, allocators: u32, values: *mut u64) -> u32;
    fn hal_gpu_release_device(device: *mut c_void);
    fn hal_gpu_upload(
        gpu: *mut c_void,
        bytes: *const u8,
        size: u32,
        pixel_format: u32,
        full: u32,
        matrix: u32,
        primaries: u32,
        chroma_location: u32,
        peak: u32,
        scene_light: u32,
        dovi: *const crate::video::DoviMapping,
        sequence: u64,
        stage: u32,
        balance_mode: u32,
        adaptation: f32,
        strength: f32,
        locked: u32,
        planes: *const crate::file_playback::DecodedPlanes,
        preview: *mut PreparedPresent,
        trace_preview: u32,
        slot: *mut u32,
    ) -> i32;
    fn hal_gpu_release(gpu: *mut c_void, slot: u32);
    fn hal_gpu_source_light(gpu: *mut c_void, slot: u32, peak: u32, scene_light: u32);
    fn hal_gpu_refresh(gpu: *mut c_void) -> f64;
    fn hal_gpu_display_peak(gpu: *mut c_void) -> u32;
    fn hal_gpu_vrr(monitor: usize) -> u32;
    fn hal_gpu_fallbacks(gpu: *mut c_void) -> u32;
    fn hal_gpu_tearing(gpu: *mut c_void) -> u32;
    fn hal_gpu_upload_times(gpu: *mut c_void, times: *mut UploadTiming, calibrate: u32) -> u32;
    fn hal_gpu_preview_times(gpu: *mut c_void, times: *mut [u64; 2]) -> u32;
    fn hal_gpu_video_configure(
        gpu: *mut c_void,
        controls: *const VideoControls,
        runtime: *const u16,
        cache: *const u16,
        weights: *const u8,
        bytes: usize,
    ) -> i32;
    fn hal_gpu_rtx_support(luid: u64, runtime: *const u16, cache: *const u16) -> u32;
    fn hal_gpu_features(luid: u64, intel: *const u16, vfg: *mut u32, xess: *mut u32, reflex: *mut u32, memc: *mut u32);
    fn hal_gpu_video_ready(gpu: *mut c_void) -> u32;
    fn hal_gpu_video_error(gpu: *mut c_void, effect: u32) -> *const c_char;
    fn hal_gpu_video_times(gpu: *mut c_void, times: *mut [f64; 3]) -> u32;
    fn hal_adapter_options(luid: u64, prefer_vfg: *mut u32) -> u32;
    fn hal_gpu_set_nr(
        gpu: *mut c_void,
        percent: u32,
        edition: u32,
        model: *const NrModelParams,
        runtime: *const u16,
        cache: *const u16,
        backend: *mut u32,
    ) -> i32;
    fn hal_gpu_flow_usage(gpu: *mut c_void, usage: *mut FlowUsage) -> u32;
    fn hal_gpu_set_flow(gpu: *mut c_void, provider: u32, preset: u32, divisor: u32, overlay: u32) -> i32;
    fn hal_gpu_prepare_hud(gpu: *mut c_void, modes: u32, proxy: u32) -> i32;
    fn hal_gpu_hud(gpu: *mut c_void, previous: u32, current: u32, modes: u32) -> i32;
    fn hal_gpu_retire_hud(gpu: *mut c_void);
    fn hal_gpu_process_source(
        gpu: *mut c_void,
        previous: u32,
        current: u32,
        previous_id: u64,
        current_id: u64,
        nr_flow: u32,
        applied: *mut u32,
        flow_stage: *mut u32,
    ) -> i32;
    fn hal_gpu_source_times(gpu: *mut c_void, times: *mut [f64; 2]) -> u32;
    fn hal_gpu_display_hdr(gpu: *mut c_void) -> u32;
    fn hal_gpu_output_hdr(gpu: *mut c_void) -> u32;
    fn hal_gpu_output_size(gpu: *mut c_void, size: *mut u32);
    fn hal_gpu_set_hdr(gpu: *mut c_void, enabled: u32) -> i32;
    fn hal_gpu_proxy_size_changed(gpu: *mut c_void) -> u32;
    fn hal_gpu_prepare_present(
        gpu: *mut c_void,
        slot: u32,
        guide: u32,
        sync: DisplaySync,
        trace_preview: u32,
        prepared: *mut PreparedPresent,
    ) -> i32;
    fn hal_gpu_present(
        gpu: *mut c_void,
        slot: u32,
        guide: u32,
        sync: DisplaySync,
        sync_interval: u32,
        prepared: *const PreparedPresent,
        reflex_frame: u64,
        reflex_ended: *mut u32,
        trace_preview: u32,
        result: *mut Presentation,
    ) -> i32;
    fn hal_gpu_reflex_configure(gpu: *mut c_void, mode: ReflexMode, preview: u32);
    fn hal_gpu_reflex_begin(gpu: *mut c_void, budget_us: u32, slept_us: *mut u64) -> u64;
    fn hal_gpu_reflex_mark(gpu: *mut c_void, frame: u64, marker: ReflexMarker);
    fn hal_gpu_reflex_report(gpu: *mut c_void, report: *mut ReflexDetails);
    fn hal_gpu_scanout(gpu: *mut c_void, batch: *mut ScanoutBatch);
    fn hal_gpu_scanout_event(gpu: *mut c_void) -> HANDLE;
    fn hal_gpu_scanout_reset(gpu: *mut c_void);
    fn hal_gpu_monitor(gpu: *mut c_void) -> usize;
    fn hal_gpu_present_blocker(gpu: *mut c_void) -> HANDLE;
    fn hal_gpu_excess_present_credits(gpu: *mut c_void) -> u64;
    fn hal_gpu_present_ready(gpu: *mut c_void, handle: HANDLE);
    fn hal_xess_create(
        gpu: *mut c_void,
        runtime: *const u16,
        width: u32,
        height: u32,
        requested: u32,
        maximum: *mut u32,
    ) -> *mut c_void;
    fn hal_xess_destroy(xess: *mut c_void);
    fn hal_xess_set_motion(xess: *mut c_void, provider: u32, preset: u32, divisor: u32) -> i32;
    fn hal_xess_attach(xess: *mut c_void) -> i32;
    fn hal_gpu_flow(gpu: *mut c_void, previous: u32, current: u32, previous_id: u64, current_id: u64) -> i32;
    fn hal_gpu_flow_event(gpu: *mut c_void) -> HANDLE;
    fn hal_gpu_reset_flow_history(gpu: *mut c_void);
    fn hal_xess_begin(xess: *mut c_void, frame: u32) -> i32;
    fn hal_xess_prepare(xess: *mut c_void, frame: u32) -> i32;
    fn hal_xess_abandon(xess: *mut c_void, frame: u32);
    fn hal_xess_present(
        xess: *mut c_void,
        slot: u32,
        reset: u32,
        motion: u32,
        sync: DisplaySync,
        factor: u32,
        frame: u32,
        result: *mut Presentation,
    ) -> i32;
}

pub(crate) fn last_error() -> String {
    unsafe { CStr::from_ptr(hal_gpu_error()) }.to_string_lossy().into_owned()
}

pub(crate) fn status(code: i32) -> Result<bool, String> {
    match code {
        1 => Ok(true),
        0 => Ok(false),
        _ => Err(last_error()),
    }
}

// Only a reference to the free-threaded D3D12 device crosses threads.
pub(crate) struct DecodeDevice(pub NonNull<c_void>);
unsafe impl Send for DecodeDevice {}
impl Drop for DecodeDevice {
    fn drop(&mut self) {
        unsafe { hal_gpu_release_device(self.0.as_ptr()) }
    }
}

// Keep each decoder lease until reserve() sees the slot's GPU fence pass.
// hal_gpu_destroy drains outstanding work before the array is dropped.
const MAX_SLOTS: usize = 10;
const MAX_ALLOCATORS: usize = 16;
type Leases = std::cell::RefCell<[Option<std::sync::Arc<crate::video::Pixels>>; MAX_SLOTS]>;
struct Device(NonNull<c_void>, Leases);

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { hal_gpu_destroy(self.0.as_ptr()) };
    }
}

pub(crate) struct Gpu(Rc<Device>);

#[derive(Debug)]
pub(crate) enum SourceError {
    Flow(String),
    Nr { message: String, has_vectors: bool },
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct UploadTiming {
    pub sequence: u64,
    pub completed_qpc: u64,
    pub millis: f64,
    pub direct_write_ms: f64,
    pub cpu_ms: f64,
    pub balance_analysis_ms: f64,
    pub tint: [f32; 4],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReflexPhase {
    Sampling,
    Rendering,
    Closed,
}

pub(crate) struct ReflexFrame {
    device: Rc<Device>,
    id: u64,
    phase: Cell<ReflexPhase>,
}

impl ReflexFrame {
    pub fn id(&self) -> u64 {
        self.id
    }

    fn mark(&self, marker: ReflexMarker) {
        unsafe { hal_gpu_reflex_mark(self.device.0.as_ptr(), self.id, marker) };
    }

    pub fn prepare(&self) {
        if self.phase.get() == ReflexPhase::Sampling {
            self.mark(ReflexMarker::SampleEnd);
            self.mark(ReflexMarker::SubmitStart);
            self.phase.set(ReflexPhase::Rendering);
        }
    }

    pub fn abandon(&self) {
        match self.phase.replace(ReflexPhase::Closed) {
            ReflexPhase::Sampling => self.mark(ReflexMarker::SampleEnd),
            ReflexPhase::Rendering => self.mark(ReflexMarker::SubmitEnd),
            ReflexPhase::Closed => {}
        }
    }
}

impl Drop for ReflexFrame {
    fn drop(&mut self) {
        self.abandon();
    }
}

pub(crate) struct Texture {
    device: Rc<Device>,
    pub slot: u32,
}

impl Drop for Texture {
    fn drop(&mut self) {
        unsafe { hal_gpu_release(self.device.0.as_ptr(), self.slot) };
    }
}

pub(crate) fn high_bitrate_runtime_present(dir: &Path) -> bool {
    [
        "nvVFXVideoSuperRes.dll",
        "nvngx_vsr.dll",
        "NVVideoEffects.dll",
        "NVCVImage.dll",
        "nvngxruntime.dll",
        "cudart64_12.dll",
    ]
    .iter()
    .all(|file| dir.join(file).is_file())
}

#[cfg(test)]
fn vsr_supported(runtime: &Path, cache: &Path) -> bool {
    rtx_support(0, runtime, cache) & VSR != 0
}

pub(crate) fn rtx_support(luid: u64, runtime: &Path, cache: &Path) -> u32 {
    if std::fs::create_dir_all(cache).is_err() {
        return 0;
    }
    let mut mask = unsafe { hal_gpu_rtx_support(luid, wide(runtime).as_ptr(), wide(cache).as_ptr()) };
    if !runtime.join("nvngx_vsr.dll").is_file() {
        mask &= !VSR;
    }
    if !runtime.join("nvngx_truehdr.dll").is_file() {
        mask &= !HDR;
    }
    mask
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Features {
    pub vfg: bool,
    pub xess: bool,
    pub memc: bool,
    pub reflex: bool,
}

pub(crate) fn features_for(luid: u64, vfg_capable: bool, runtime: &Path) -> Features {
    let (mut cuda, mut xess, mut reflex, mut memc) = (0, 0, 0, 0);
    unsafe {
        hal_gpu_features(luid, wide(&runtime.join("intel")).as_ptr(), &mut cuda, &mut xess, &mut reflex, &mut memc);
    }
    let dir = runtime.join("nvidia-vfg");
    let vfg = vfg_capable
        && cuda != 0
        && [
            "nvVFXVideoFrameGeneration.dll",
            "NVVideoEffects.dll",
            "NVCVImage.dll",
            "nvngxruntime.dll",
            "cudart64_12.dll",
        ]
        .iter()
        .all(|name| dir.join(name).is_file());
    Features { vfg, xess: xess != 0, reflex: reflex != 0, memc: memc != 0 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VrrMode {
    Disabled,
    Fullscreen,
    WindowedAndFullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VrrStatus {
    pub mode: Option<VrrMode>,
    pub supported: Option<bool>,
    pub possible: bool,
    pub requested: bool,
    pub active: bool,
}

impl Gpu {
    #[cfg(test)]
    pub fn new(window: HWND) -> Result<Self, String> {
        Self::on_adapter(window, 0)
    }

    pub fn on_adapter(window: HWND, luid: u64) -> Result<Self, String> {
        let device = NonNull::new(unsafe { hal_gpu_create(window.0, luid) }).ok_or_else(last_error)?;
        let gpu = Self(Rc::new(Device(device, Default::default())));
        if luid != 0 && gpu.adapter_id() != luid {
            return Err("Unexpected D3D12 adapter".into());
        }
        if gpu.pool().0 == 0 {
            return Err("Incompatible GPU pool capacities".into());
        }
        Ok(gpu)
    }

    pub fn pool(&self) -> (u32, [u64; 8]) {
        let mut values = [0; 8];
        let caps = unsafe { hal_gpu_pool(self.handle(), MAX_SLOTS as u32, MAX_ALLOCATORS as u32, values.as_mut_ptr()) };
        (caps, values)
    }

    pub fn decode_device(&self) -> DecodeDevice {
        DecodeDevice(NonNull::new(unsafe { hal_gpu_decode_device(self.handle()) }).unwrap())
    }

    pub fn adapter_id(&self) -> u64 {
        unsafe { hal_gpu_adapter_id(self.handle()) }
    }

    pub fn handle(&self) -> *mut c_void {
        self.0.0.as_ptr()
    }

    #[cfg(test)]
    fn format(&self, width: u32, height: u32) -> Result<(), String> {
        status(unsafe { hal_gpu_format(self.handle(), width, height, 0) }).map(|_| ())
    }

    #[cfg(test)]
    fn read_surface(&self, texture: &Texture, format: crate::video::VideoFormat) -> Vec<u8> {
        self.read_input(texture, format, false)
    }

    #[cfg(test)]
    fn read_input(&self, texture: &Texture, format: crate::video::VideoFormat, generation: bool) -> Vec<u8> {
        let pixel_bytes = if format.is_hdr() { 8 } else { 4 };
        let mut data = vec![0; format.width as usize * format.height as usize * pixel_bytes];
        assert!(
            status(unsafe {
                hal_gpu_read_surface(self.handle(), texture.slot, generation.into(), data.as_mut_ptr(), data.len())
            })
            .unwrap()
        );
        data
    }

    #[cfg(test)]
    pub fn read_sdr_row(&self, texture: &Texture, width: u32) -> Vec<u32> {
        let mut row = vec![0u32; width as usize];
        assert!(status(unsafe { hal_gpu_read_row(self.handle(), texture.slot, 10, row.as_mut_ptr().cast()) }).unwrap());
        row
    }

    #[cfg(test)]
    pub fn read_hdr_row(&self, texture: &Texture, width: u32, hdr: bool, peak: u32) -> Vec<u32> {
        unsafe extern "C" {
            fn hal_gpu_probe_hdr(
                device: *mut c_void,
                slot: u32,
                hdr: u32,
                peak: u32,
                output: *mut u8,
                width: u32,
            ) -> i32;
        }
        let mut row = vec![0u32; width as usize];
        assert!(
            status(unsafe {
                hal_gpu_probe_hdr(self.handle(), texture.slot, u32::from(hdr), peak, row.as_mut_ptr().cast(), width)
            })
            .unwrap()
        );
        row
    }

    pub fn prepare_capture_balance(&self, mode: WhiteBalance) -> Result<(), String> {
        if mode == WhiteBalance::Off {
            return Ok(());
        }
        status(unsafe { hal_gpu_prepare_capture_balance(self.handle(), mode as u32) }).map(|_| ())
    }

    pub fn set_format(&self, format: crate::video::VideoFormat) -> Result<(), String> {
        status(unsafe { hal_gpu_format(self.handle(), format.width, format.height, format.transfer as u32) })
            .map(|_| ())
    }

    pub fn resize(&self, width: u32, height: u32) -> Result<(), String> {
        status(unsafe { hal_gpu_resize(self.handle(), width, height) }).map(|_| ())
    }

    pub fn texture(&self, slot: u32) -> Texture {
        Texture { device: self.0.clone(), slot }
    }

    #[cfg(test)]
    pub fn upload(&self, frame: &CaptureFrame, stage: bool) -> Result<Option<Texture>, String> {
        self.upload_balanced(frame, stage, WhiteBalance::Off, 1.0)
    }

    #[cfg(test)]
    pub fn upload_balanced(
        &self,
        frame: &CaptureFrame,
        stage: bool,
        mode: WhiteBalance,
        adaptation: f32,
    ) -> Result<Option<Texture>, String> {
        self.upload_adjusted(frame, stage, mode, adaptation, 1.0, false)
    }

    #[cfg(test)]
    pub fn upload_adjusted(
        &self,
        frame: &CaptureFrame,
        stage: bool,
        mode: WhiteBalance,
        adaptation: f32,
        strength: f32,
        locked: bool,
    ) -> Result<Option<Texture>, String> {
        Ok(self
            .upload_frame(frame, stage, mode, adaptation, strength, locked, PreviewDraw::Separate)?
            .map(|(texture, _)| texture))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upload_frame(
        &self,
        frame: &CaptureFrame,
        stage: bool,
        mode: WhiteBalance,
        adaptation: f32,
        strength: f32,
        locked: bool,
        draw: PreviewDraw,
    ) -> Result<Option<(Texture, Option<PreparedPresent>)>, String> {
        let mut prepared = PreparedPresent::default();
        let mut slot = 0;
        let bytes = &frame.pixels.bytes;
        let color = frame.pixels.color;
        let result = unsafe {
            hal_gpu_upload(
                self.handle(),
                bytes.as_ptr(),
                bytes.len() as u32,
                frame.format.pixel as u32,
                u32::from(frame.format.full_range),
                color.matrix,
                color.primaries,
                color.chroma_location,
                color.peak(frame.format.transfer),
                u32::from(color.scene_peak > 0),
                frame.pixels.dovi.as_deref().map_or(std::ptr::null(), std::ptr::from_ref),
                frame.sequence,
                stage.into(),
                mode as u32,
                adaptation,
                strength,
                locked.into(),
                frame.pixels.surface.as_ref().map_or(std::ptr::null(), |s| &s.planes),
                if draw == PreviewDraw::Separate { std::ptr::null_mut() } else { &mut prepared },
                u32::from(draw == PreviewDraw::CombinedWithTrace),
                &mut slot,
            )
        };
        if !status(result)? {
            return Ok(None);
        }
        self.0.1.borrow_mut()[slot as usize] = frame.pixels.surface.as_ref().map(|_| frame.pixels.clone());
        Ok(Some((self.texture(slot), (prepared.fence != 0).then_some(prepared))))
    }

    pub fn update_display_light(&self, texture: &Texture, frame: &CaptureFrame) {
        let color = frame.pixels.color;
        unsafe {
            hal_gpu_source_light(
                self.handle(),
                texture.slot,
                color.peak(frame.format.transfer),
                u32::from(color.scene_peak > 0),
            )
        };
    }

    pub fn configure_nr(
        &self,
        percent: u32,
        selected: NrModel,
        tuning: NrTuning,
        runtime: &Path,
        cache: &Path,
    ) -> Result<u32, String> {
        let mut backend = 0;
        let percent = if tuning.intensity == 0 { 0 } else { percent };
        let model = NrModelParams::new(selected.preset, tuning);
        status(unsafe {
            hal_gpu_set_nr(
                self.handle(),
                percent,
                selected.edition as u32,
                &model,
                wide(runtime).as_ptr(),
                wide(cache).as_ptr(),
                &mut backend,
            )
        })?;
        Ok(backend)
    }

    pub fn flow(
        &self,
        previous: &Texture,
        current: &Texture,
        previous_id: u64,
        current_id: u64,
    ) -> Result<bool, String> {
        status(unsafe { hal_gpu_flow(self.handle(), previous.slot, current.slot, previous_id, current_id) })
    }

    pub fn flow_event(&self) -> Option<HANDLE> {
        let handle = unsafe { hal_gpu_flow_event(self.handle()) };
        (!handle.is_invalid()).then_some(handle)
    }

    pub fn reset_flow_history(&self) {
        unsafe { hal_gpu_reset_flow_history(self.handle()) };
    }

    pub fn configure_flow(&self, flow: FlowSettings, needed: bool, overlay: bool) -> Result<(), String> {
        let provider = if needed { flow.provider as u32 } else { 0 };
        status(unsafe {
            hal_gpu_set_flow(self.handle(), provider, flow.preset() as u32, flow.scale as u32, overlay.into())
        })
        .map(|_| ())
    }

    pub fn flow_usage(&self) -> (bool, FlowUsage) {
        let mut usage = FlowUsage::default();
        let active = unsafe { hal_gpu_flow_usage(self.handle(), &mut usage) } != 0;
        (active, usage)
    }

    pub fn prepare_hud(&self, modes: u32, xess: bool) -> Result<(), String> {
        status(unsafe { hal_gpu_prepare_hud(self.handle(), modes, u32::from(xess)) }).map(|_| ())
    }

    pub fn retire_hud(&self) {
        unsafe { hal_gpu_retire_hud(self.handle()) };
    }

    pub fn protect_hud(&self, previous: &Texture, current: &Texture, modes: u32) -> Result<(), String> {
        if !status(unsafe { hal_gpu_hud(self.handle(), previous.slot, current.slot, modes) })? {
            return Err("HUD source allocator unavailable".into());
        }
        Ok(())
    }

    pub fn process_source(
        &self,
        current: &Texture,
        id: u64,
        previous: Option<(&Texture, u64)>,
        nr_flow: bool,
    ) -> Result<u32, SourceError> {
        let (prior, prior_id) = previous.map_or((u32::MAX, 0), |(texture, id)| (texture.slot, id));
        let (mut applied, mut flow_stage) = (0, 0);
        let code = unsafe {
            hal_gpu_process_source(
                self.handle(),
                prior,
                current.slot,
                prior_id,
                id,
                nr_flow.into(),
                &mut applied,
                &mut flow_stage,
            )
        };
        status(code).map_err(|message| {
            if flow_stage != 0 {
                SourceError::Flow(message)
            } else {
                SourceError::Nr { message, has_vectors: applied & 1 != 0 }
            }
        })?;
        Ok(applied)
    }

    pub fn source_times(&self) -> impl Iterator<Item = [f64; 2]> {
        let mut samples = [[-1.0; 2]; MAX_SLOTS];
        let count = unsafe { hal_gpu_source_times(self.handle(), samples.as_mut_ptr()) };
        samples.into_iter().take(count as usize)
    }

    pub fn prepare_present(
        &self,
        texture: &Texture,
        guide: &Texture,
        sync: DisplaySync,
        trace_preview: bool,
    ) -> Result<Option<PreparedPresent>, String> {
        let mut prepared = PreparedPresent::default();
        let code = unsafe {
            hal_gpu_prepare_present(self.handle(), texture.slot, guide.slot, sync, trace_preview.into(), &mut prepared)
        };
        Ok((status(code)? && prepared.fence != 0).then_some(prepared))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &self,
        texture: &Texture,
        guide: &Texture,
        sync: DisplaySync,
        sync_interval: u32,
        prepared: Option<&PreparedPresent>,
        reflex: Option<&ReflexFrame>,
        trace_preview: bool,
    ) -> Result<Option<Presentation>, String> {
        let mut result = Presentation::default();
        let mut reflex_ended = 0;
        let reflex_id = reflex.filter(|frame| frame.phase.get() == ReflexPhase::Rendering).map_or(0, |frame| frame.id);
        let code = unsafe {
            hal_gpu_present(
                self.handle(),
                texture.slot,
                guide.slot,
                sync,
                sync_interval,
                prepared.map_or(std::ptr::null(), |token| token),
                reflex_id,
                &mut reflex_ended,
                trace_preview.into(),
                &mut result,
            )
        };
        if reflex_ended != 0
            && let Some(frame) = reflex
        {
            frame.phase.set(ReflexPhase::Closed);
        }
        let presented = status(code)?;
        Ok(presented.then_some(result))
    }

    pub fn configure_reflex(&self, mode: ReflexMode, native_present: bool) {
        unsafe { hal_gpu_reflex_configure(self.handle(), mode, native_present.into()) }
    }

    pub fn begin_reflex(&self, interval: Duration) -> (Option<ReflexFrame>, Option<Duration>) {
        let mut slept = u64::MAX;
        let budget = interval.as_micros().clamp(8_000, u128::from(u32::MAX)) as u32;
        let id = unsafe { hal_gpu_reflex_begin(self.handle(), budget, &mut slept) };
        let frame =
            (id != 0).then(|| ReflexFrame { device: self.0.clone(), id, phase: Cell::new(ReflexPhase::Sampling) });
        (frame, (slept != u64::MAX).then(|| Duration::from_micros(slept)))
    }

    pub fn reflex_report(&self) -> ReflexDetails {
        let mut details = ReflexDetails::default();
        unsafe { hal_gpu_reflex_report(self.handle(), &mut details) };
        details
    }

    pub fn scanout(&self) -> ScanoutBatch {
        let mut batch = ScanoutBatch {
            samples: [ScanoutSample::default(); 64],
            max_gap_qpc: 0,
            count: 0,
            overrun: 0,
            disjoint: 0,
            composition: -2,
        };
        unsafe { hal_gpu_scanout(self.handle(), &mut batch) };
        batch
    }

    pub fn scanout_event(&self) -> Option<HANDLE> {
        let handle = unsafe { hal_gpu_scanout_event(self.handle()) };
        (!handle.is_invalid()).then_some(handle)
    }

    pub fn reset_scanout(&self) {
        unsafe { hal_gpu_scanout_reset(self.handle()) };
    }

    pub fn monitor(&self) -> usize {
        unsafe { hal_gpu_monitor(self.handle()) }
    }

    pub fn present_blocker(&self) -> Option<HANDLE> {
        let handle = unsafe { hal_gpu_present_blocker(self.handle()) };
        (!handle.is_invalid()).then_some(handle)
    }

    pub fn present_ready(&self, handle: HANDLE) {
        unsafe { hal_gpu_present_ready(self.handle(), handle) }
    }

    pub fn excess_present_credits(&self) -> u64 {
        unsafe { hal_gpu_excess_present_credits(self.handle()) }
    }

    pub fn refresh(&self) -> Option<f64> {
        let hz = unsafe { hal_gpu_refresh(self.handle()) };
        (hz > 0.).then_some(hz)
    }

    pub fn display_peak(&self) -> u32 {
        unsafe { hal_gpu_display_peak(self.handle()) }
    }

    pub fn vrr_status(monitor: usize) -> Option<VrrStatus> {
        let flags = unsafe { hal_gpu_vrr(monitor) };
        (flags & 8 != 0).then_some(VrrStatus {
            mode: match (flags >> 6) & 3 {
                1 => Some(VrrMode::Disabled),
                2 => Some(VrrMode::Fullscreen),
                3 => Some(VrrMode::WindowedAndFullscreen),
                _ => None,
            },
            supported: (flags & 16 != 0).then_some(flags & 32 != 0),
            possible: flags & 1 != 0,
            requested: flags & 2 != 0,
            active: flags & 4 != 0,
        })
    }

    pub fn collect_fallbacks(&self, log: &mut crate::fallbacks::FallbackLog) {
        use crate::fallbacks::Reason;
        let flags = unsafe { hal_gpu_fallbacks(self.handle()) };
        // Gpu::Fallback in native/gpu.h
        for (bit, reason) in [
            (1, Reason::DisplayQueue),
            (2, Reason::FlowCost),
            (4, Reason::NrMemory),
            (8, Reason::Precision),
            (16, Reason::SpatialReuse),
            (32, Reason::NguSize),
            (128, Reason::NisScale),
            (256, Reason::Heap),
        ] {
            if flags & bit != 0 {
                log.note(reason);
            }
        }
    }

    pub fn tearing_supported(&self) -> bool {
        unsafe { hal_gpu_tearing(self.handle()) != 0 }
    }

    pub fn preview_times(&self) -> impl Iterator<Item = [u64; 2]> + use<> {
        let mut times = [[0; 2]; 3];
        let count = unsafe { hal_gpu_preview_times(self.handle(), times.as_mut_ptr()) };
        times.into_iter().take(count as usize)
    }

    pub fn upload_times(&self, calibrate: bool) -> impl Iterator<Item = UploadTiming> + use<> {
        let mut times = [UploadTiming::default(); MAX_SLOTS];
        let count = unsafe { hal_gpu_upload_times(self.handle(), times.as_mut_ptr(), calibrate.into()) };
        times.into_iter().take(count as usize)
    }

    pub fn configure_video(&self, config: VideoEnhancement, runtime: &Path, cache: &Path) -> Result<(), String> {
        let [peak, middle_gray, contrast, saturation] = config.hdr_values();
        let controls = VideoControls {
            vsr_quality: config.quality,
            vsr_model: config.vsr_model,
            hdr: u32::from(config.hdr),
            peak,
            middle_gray,
            contrast,
            saturation,
            upscaler: config.upscaler,
            ngu_mode: config.ngu_mode,
            ngu_quality: config.ngu_quality,
            ngu_precision: config.ngu_precision,
            sharpness: config.sharpness().unwrap_or(0) as u32,
        };
        let archive = if config.upscaler == Upscaler::Ngu { crate::ngu::load() } else { None };
        let weights = archive.as_deref().unwrap_or_default();
        let runtime = wide(runtime);
        let cache = wide(cache);
        status(unsafe {
            hal_gpu_video_configure(
                self.handle(),
                &controls,
                runtime.as_ptr(),
                cache.as_ptr(),
                weights.as_ptr(),
                weights.len(),
            )
        })
        .map(|_| ())
    }

    pub fn video_ready(&self) -> u32 {
        unsafe { hal_gpu_video_ready(self.handle()) }
    }

    pub fn video_error(&self, effect: u32) -> String {
        unsafe { CStr::from_ptr(hal_gpu_video_error(self.handle(), effect)) }.to_string_lossy().into_owned()
    }

    pub fn video_times(&self) -> impl Iterator<Item = [f64; 3]> {
        let mut times = [[0.0; 3]; MAX_ALLOCATORS];
        let count = unsafe { hal_gpu_video_times(self.handle(), times.as_mut_ptr()) };
        times.into_iter().take(count as usize)
    }

    pub fn display_hdr(&self) -> bool {
        unsafe { hal_gpu_display_hdr(self.handle()) != 0 }
    }

    pub fn output_hdr(&self) -> bool {
        unsafe { hal_gpu_output_hdr(self.handle()) != 0 }
    }

    pub fn output_size(&self) -> [u32; 2] {
        let mut size = [0; 2];
        unsafe {
            hal_gpu_output_size(self.handle(), size.as_mut_ptr());
        }
        size
    }

    pub fn set_hdr(&self, enabled: bool) -> Result<(), String> {
        status(unsafe { hal_gpu_set_hdr(self.handle(), enabled.into()) }).map(|_| ())
    }

    pub fn proxy_size_changed(&self) -> bool {
        unsafe { hal_gpu_proxy_size_changed(self.handle()) != 0 }
    }

    pub fn load_xess(&self, path: &Path, width: u32, height: u32, requested: u32) -> Result<Xess, String> {
        let path = wide(path);
        let mut maximum = 2;
        let handle = NonNull::new(unsafe {
            hal_xess_create(self.handle(), path.as_ptr(), width, height, requested, &mut maximum)
        })
        .ok_or_else(last_error)?;
        Ok(Xess { handle, maximum, _gpu: self.0.clone(), motion_available: true })
    }
}

pub(crate) struct Xess {
    pub maximum: u32,
    handle: NonNull<c_void>,
    _gpu: Rc<Device>,
    motion_available: bool,
}

impl Xess {
    pub fn set_motion(&mut self, flow: FlowSettings) -> Result<(), String> {
        let provider = if flow.enabled { flow.provider as u32 } else { 0 };
        let result = status(unsafe {
            hal_xess_set_motion(self.handle.as_ptr(), provider, flow.preset() as u32, flow.scale as u32)
        });
        self.motion_available = matches!(result, Ok(true));
        result.map(|_| ())
    }

    pub fn motion_available(&self) -> bool {
        self.motion_available
    }

    pub fn begin_frame(&self, frame: u32) -> Result<(), String> {
        status(unsafe { hal_xess_begin(self.handle.as_ptr(), frame) }).map(|_| ())
    }

    pub fn prepare_frame(&self, frame: u32) -> Result<(), String> {
        status(unsafe { hal_xess_prepare(self.handle.as_ptr(), frame) }).map(|_| ())
    }

    pub fn abandon_frame(&self, frame: u32) {
        unsafe {
            hal_xess_abandon(self.handle.as_ptr(), frame);
        }
    }

    pub fn attach(&self) -> Result<bool, String> {
        status(unsafe { hal_xess_attach(self.handle.as_ptr()) })
    }

    pub fn present(
        &self,
        texture: &Texture,
        reset: bool,
        motion: u32,
        sync: DisplaySync,
        factor: u32,
        frame: u32,
    ) -> Result<Option<Presentation>, String> {
        let mut result = Presentation::default();
        Ok(status(unsafe {
            hal_xess_present(self.handle.as_ptr(), texture.slot, reset as u32, motion, sync, factor, frame, &mut result)
        })?
        .then_some(result))
    }
}

impl Drop for Xess {
    fn drop(&mut self) {
        unsafe { hal_xess_destroy(self.handle.as_ptr()) }
    }
}

#[cfg(test)]
pub(crate) mod vfg_output_test;

#[cfg(test)]
mod xess_output_test;

#[cfg(test)]
mod nr_output_test;

#[cfg(test)]
mod white_balance_test;

#[cfg(test)]
mod tests;
