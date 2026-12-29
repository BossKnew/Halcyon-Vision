use super::{AvSync, Endpoint, FileClock, Packet, SAMPLE_RATE, Stereo, Timeline, host_time};
use crate::wide;
use std::{
    collections::VecDeque,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_DevNode_PropertyW, CR_SUCCESS, HDEVINFO, SP_DEVICE_INTERFACE_DATA, SP_DEVINFO_DATA,
            SetupDiCreateDeviceInfoList, SetupDiDestroyDeviceInfoList, SetupDiGetDeviceInterfaceDetailW,
            SetupDiOpenDeviceInterfaceW,
        },
        FunctionDiscovery::{PKEY_Device_ContainerId, PKEY_Device_FriendlyName},
        Properties::{DEVPKEY_Device_ContainerId, DEVPROP_TYPE_GUID, DEVPROPTYPE},
    },
    Foundation::{E_FAIL, ERROR_INSUFFICIENT_BUFFER, HANDLE, PROPERTYKEY, WAIT_FAILED, WAIT_OBJECT_0},
    Media::Audio::*,
    System::{
        Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
            STGM_READ,
            StructuredStorage::{PropVariantClear, PropVariantToGUID, PropVariantToStringAlloc},
        },
        Threading::{CreateEventW, SetEvent, WaitForMultipleObjects},
    },
};
use windows_core::{Error, GUID, PCWSTR, PWSTR, Result, implement};

fn hardware_container(id: GUID) -> bool {
    id != GUID::from_u128(0) && id != GUID::from_u128(0x00000000_0000_0000_ffff_ffffffffffff)
}

struct DeviceInfo(HDEVINFO);

impl Drop for DeviceInfo {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn device_container(link: &str) -> Option<GUID> {
    let link = wide(link);
    let mut kind = DEVPROPTYPE::default();
    unsafe {
        let set = DeviceInfo(SetupDiCreateDeviceInfoList(None, None).ok()?);
        let mut interface =
            SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
        SetupDiOpenDeviceInterfaceW(set.0, PCWSTR(link.as_ptr()), 0, Some(&mut interface)).ok()?;
        let mut node = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        // Asking only for DeviceInfoData fills the node and reports the missing detail buffer.
        let result = SetupDiGetDeviceInterfaceDetailW(set.0, &interface, None, 0, None, Some(&mut node));
        if result.is_err_and(|error| error.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult()) {
            return None;
        }
        let mut container = GUID::from_u128(0);
        let mut bytes = size_of::<GUID>() as u32;
        if CM_Get_DevNode_PropertyW(
            node.DevInst,
            &DEVPKEY_Device_ContainerId,
            &mut kind,
            Some(ptr::from_mut(&mut container).cast()),
            &mut bytes,
            0,
        ) == CR_SUCCESS
            && kind == DEVPROP_TYPE_GUID
            && hardware_container(container)
        {
            Some(container)
        } else {
            None
        }
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

unsafe fn task_string(value: PWSTR) -> Result<String> {
    let result = unsafe { value.to_string() };
    unsafe {
        CoTaskMemFree(Some(value.0.cast()));
    }
    result.map_err(Error::from)
}

pub(crate) fn endpoints() -> Result<Vec<Endpoint>> {
    unsafe {
        let devices = enumerator()?.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut endpoints = Vec::new();
        for index in 0..devices.GetCount()? {
            let device = devices.Item(index)?;
            let id = task_string(device.GetId()?)?;
            let store = device.OpenPropertyStore(STGM_READ)?;
            let mut value = store.GetValue(&PKEY_Device_FriendlyName)?;
            let name = PropVariantToStringAlloc(&value).and_then(|text| task_string(text));
            let _ = PropVariantClear(&mut value);
            let name = name.unwrap_or_else(|_| id.clone());
            let container = store.GetValue(&PKEY_Device_ContainerId).ok().and_then(|mut value| {
                let result = PropVariantToGUID(&value).ok().filter(|&id| hardware_container(id));
                let _ = PropVariantClear(&mut value);
                result
            });
            endpoints.push(Endpoint { id, name, container });
        }
        endpoints.sort_by_key(|endpoint| endpoint.name.to_lowercase());
        Ok(endpoints)
    }
}

pub(crate) enum Source {
    Embedded(Receiver<Packet>),
    File(Receiver<Packet>, Arc<FileClock>),
    Endpoint(String),
    Auto { video_id: String, video_name: String },
}

pub(crate) struct AudioWorker {
    events: Arc<WorkerEvents>,
    thread: Option<JoinHandle<()>>,
}

struct WorkerEvents {
    stop: OwnedHandle,
    reopen: OwnedHandle,
}

fn event() -> Result<OwnedHandle> {
    let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null())? };
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

fn handle(event: &OwnedHandle) -> HANDLE {
    HANDLE(event.as_raw_handle())
}

impl AudioWorker {
    pub fn start(source: Source, sync: Arc<AvSync>) -> Result<Self> {
        let events = Arc::new(WorkerEvents { stop: event()?, reopen: event()? });
        let control = events.clone();
        let thread = thread::spawn(move || {
            if let Err(error) = run(source, &sync, &control) {
                sync.error(format!("Audio monitoring failed ({error})."));
            }
        });
        Ok(Self { events, thread: Some(thread) })
    }

    pub fn reopen(&self) {
        unsafe {
            let _ = SetEvent(handle(&self.events.reopen));
        }
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(handle(&self.events.stop));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Com;

impl Com {
    fn start() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

#[implement(IMMNotificationClient)]
struct DefaultOutputChanged(Arc<WorkerEvents>);

impl IMMNotificationClient_Impl for DefaultOutputChanged_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eMultimedia {
            unsafe {
                SetEvent(handle(&self.0.reopen))?;
            }
        }
        Ok(())
    }
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

struct OutputNotifications {
    devices: IMMDeviceEnumerator,
    callback: IMMNotificationClient,
}

impl OutputNotifications {
    fn register(devices: &IMMDeviceEnumerator, events: Arc<WorkerEvents>) -> Result<Self> {
        let callback: IMMNotificationClient = DefaultOutputChanged(events).into();
        unsafe {
            devices.RegisterEndpointNotificationCallback(&callback)?;
        }
        Ok(Self { devices: devices.clone(), callback })
    }
}

impl Drop for OutputNotifications {
    fn drop(&mut self) {
        unsafe {
            let _ = self.devices.UnregisterEndpointNotificationCallback(&self.callback);
        }
    }
}

// Select a supported shared engine period close to 5 ms. The device may
// expose a larger minimum or be locked at its default by another stream.
fn short_period(normal: u32, quantum: u32, min: u32, max: u32) -> Option<u32> {
    if quantum == 0 || min == 0 || min > max {
        return None;
    }
    let frames = min.max(SAMPLE_RATE / 200).div_ceil(quantum).checked_mul(quantum)?;
    (frames <= max && frames < normal).then_some(frames)
}

struct Stream {
    period: Option<u32>,
    client: IAudioClient,
    event: OwnedHandle,
}

impl Stream {
    fn open(device: &IMMDevice, live_output: bool) -> Result<Self> {
        let event = event()?;
        let format = WAVEFORMATEX {
            wFormatTag: 3, // IEEE float
            nChannels: 2,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // Use a fresh client for the original resampling path if the
        // endpoint rejects either the format or short-period activation.
        if live_output && let Ok((client, period)) = Self::try_short(device, &format, &event) {
            return Ok(Self { client, event, period: Some(period) });
        }
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                0,
                0,
                &format,
                None,
            )?;
            client.SetEventHandle(handle(&event))?;
        }
        Ok(Self { client, event, period: None })
    }

    fn try_short(device: &IMMDevice, format: &WAVEFORMATEX, event: &OwnedHandle) -> Result<(IAudioClient, u32)> {
        use windows_core::Interface;
        let client: IAudioClient3 = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let (mut normal, mut quantum, mut min, mut max) = (0, 0, 0, 0);
        unsafe {
            client.GetSharedModeEnginePeriod(format, &mut normal, &mut quantum, &mut min, &mut max)?;
            let period = short_period(normal, quantum, min, max).ok_or_else(|| Error::from_hresult(E_FAIL))?;
            client.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, period, format, None)?;
            client.SetEventHandle(handle(event))?;
            Ok((client.cast()?, period))
        }
    }
}

#[test]
fn short_audio_period_respects_endpoint_limits() {
    assert_eq!(short_period(480, 48, 144, 480), Some(240));
    assert_eq!(short_period(480, 64, 256, 480), Some(256));
    assert_eq!(short_period(480, 128, 257, 480), Some(384));
    assert_eq!(short_period(480, 480, 480, 480), None);
    assert_eq!(short_period(480, 0, 0, 0), None);
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct Clock {
    inner: IAudioClock,
    frequency: u64,
}

impl Clock {
    fn get(client: &IAudioClient) -> Option<Self> {
        unsafe {
            let inner: IAudioClock = client.GetService().ok()?;
            let frequency = inner.GetFrequency().ok()?;
            (frequency != 0).then_some(Self { inner, frequency })
        }
    }

    fn play_time(&self, submitted: u64, fallback: f64) -> Option<f64> {
        let (mut position, mut qpc) = (0, 0);
        if unsafe { self.inner.GetPosition(&mut position, Some(&mut qpc)) }.is_ok() && qpc != 0 {
            let estimated =
                qpc as f64 / 1e7 + submitted as f64 / f64::from(SAMPLE_RATE) - position as f64 / self.frequency as f64;
            if (estimated - fallback).abs() < 0.020 {
                return Some(estimated);
            }
        }
        None
    }
}

fn capture_packets(client: &IAudioCaptureClient, timeline: &mut Timeline) -> Result<u64> {
    let mut captured = 0;
    unsafe {
        while client.GetNextPacketSize()? != 0 {
            let (mut data, mut frames, mut flags, mut qpc) = (ptr::null_mut(), 0, 0, 0);
            client.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
            if frames == 0 {
                break;
            }
            let now = host_time();
            let timestamp = qpc as f64 / 1e7;
            let fallback = now - f64::from(frames) / f64::from(SAMPLE_RATE);
            let time = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0
                && qpc != 0
                && (timestamp - fallback).abs() < 0.150
            {
                timestamp
            } else {
                timeline.estimated_clock = true;
                fallback
            };
            let discontinuity = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                timeline.push_frames(time, SAMPLE_RATE, discontinuity, std::iter::repeat_n([0.0; 2], frames as usize));
            } else {
                let samples = std::slice::from_raw_parts(data.cast::<Stereo>(), frames as usize);
                timeline.push_frames(time, SAMPLE_RATE, discontinuity, samples.iter().copied());
            }
            client.ReleaseBuffer(frames)?;
            captured += u64::from(frames);
        }
    }
    Ok(captured)
}

enum StreamExit {
    Stop,
    Reopen,
}

#[derive(Default)]
struct Recovery {
    started: bool,
    error: Option<String>,
}

fn run(source: Source, sync: &AvSync, events: &Arc<WorkerEvents>) -> Result<()> {
    let _com = Com::start()?;
    let handles = [handle(&events.stop), handle(&events.reopen)];
    let mut retry_ms = 0;
    let mut recovery = Recovery::default();
    loop {
        let signal = unsafe { WaitForMultipleObjects(&handles, false, retry_ms) };
        if signal == WAIT_OBJECT_0 {
            return Ok(());
        }
        if signal == WAIT_FAILED {
            return Err(Error::from_thread());
        }
        match run_streams(&source, sync, events, &mut recovery) {
            Ok(StreamExit::Stop) => return Ok(()),
            Ok(StreamExit::Reopen) => retry_ms = 0,
            Err(error) => {
                let message = format!("Audio monitoring is reconnecting ({error}).");
                sync.error(message.clone());
                recovery.error = Some(message);
                retry_ms = 1_000;
            }
        }
    }
}

fn run_streams(
    source: &Source,
    sync: &AvSync,
    events: &Arc<WorkerEvents>,
    recovery: &mut Recovery,
) -> Result<StreamExit> {
    let devices = enumerator()?;
    let _notifications = OutputNotifications::register(&devices, events.clone()).ok();
    let (endpoint, packets, file_clock) = match source {
        Source::Auto { video_id, video_name } => {
            let id = super::matched_endpoint(&endpoints()?, device_container(video_id), video_name)
                .ok_or_else(|| Error::new(E_FAIL, "No matching capture audio endpoint."))?;
            (Some(id), None, None)
        }
        Source::Endpoint(id) => (Some(id.clone()), None, None),
        Source::Embedded(receiver) => (None, Some(receiver), None),
        Source::File(receiver, clock) => (None, Some(receiver), Some(clock)),
    };
    let input = endpoint
        .map(|id| {
            let id = wide(&id);
            let device = unsafe { devices.GetDevice(PCWSTR(id.as_ptr()))? };
            Stream::open(&device, false)
        })
        .transpose()?;
    let capture: Option<IAudioCaptureClient> =
        input.as_ref().map(|stream| unsafe { stream.client.GetService() }).transpose()?;
    let output =
        Stream::open(&unsafe { devices.GetDefaultAudioEndpoint(eRender, eMultimedia)? }, file_clock.is_none())?;
    let render: IAudioRenderClient = unsafe { output.client.GetService()? };
    let clock = Clock::get(&output.client);
    let capacity = unsafe { output.client.GetBufferSize()? };
    let mut scratch = vec![[0.0; 2]; capacity as usize];
    // A shared-mode endpoint often reserves more than two full periods.
    // Leave 3/4 of a period for scheduling jitter. Keep the file clock and
    // devices with unknown periods on the original full-buffer policy.
    let mut default_100ns = 0i64;
    let normal = unsafe { output.client.GetDevicePeriod(Some(&mut default_100ns), None) };
    let period = output.period.unwrap_or_else(|| {
        if normal.is_ok() && (1..=1_000_000).contains(&default_100ns) {
            (default_100ns as u64 * u64::from(SAMPLE_RATE)).div_ceil(10_000_000) as u32
        } else {
            0
        }
    });
    let mut queue_target =
        if file_clock.is_some() || period == 0 { capacity } else { capacity.min((period * 7).div_ceil(4)) };
    let mut submitted = u64::from(queue_target);
    let mut budget = super::HistoryBudget::new(file_clock.is_some(), period, capacity, Instant::now());
    let mut timeline = Timeline { file: file_clock.is_some(), ..Default::default() };
    timeline.history_seconds = budget.update(sync, Instant::now(), queue_target);
    let mut file_ended = false;
    let mut received = sync.report.lock().unwrap().input_frames;
    let mut have_played = false;
    let mut offsets = VecDeque::with_capacity(1024);
    let mut handles = vec![handle(&events.stop), handle(&events.reopen), handle(&output.event)];
    unsafe {
        let _ = render.GetBuffer(queue_target)?;
        render.ReleaseBuffer(queue_target, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        if let Some(input) = &input {
            handles.push(handle(&input.event));
            input.client.Start()?;
        }
        if (recovery.started || recovery.error.is_some())
            && let Source::Embedded(packets) = source
        {
            // Discard live PCM queued against the previous output clock.
            while packets.try_recv().is_ok() {}
        }
        output.client.Start()?;
        {
            let mut report = sync.report.lock().unwrap();
            report.requested_period_frames = output.period;
            report.device_period_frames = period;
            report.normal_period |= file_clock.is_none() && output.period.is_none();
            report.buffer_frames = capacity;
            report.queue_target_frames = queue_target;
            if recovery.started {
                report.stream_reopens += 1;
            }
            recovery.started = true;
            if let Some(message) = recovery.error.take()
                && report.error == message
            {
                report.error.clear();
            }
        }
        let mut last_input = Instant::now();
        let mut last_output = last_input;
        const STALL_TIMEOUT: Duration = Duration::from_secs(2);
        loop {
            let signal = WaitForMultipleObjects(&handles, false, 100);
            if signal == WAIT_OBJECT_0 || signal.0 == WAIT_OBJECT_0.0 + 1 {
                if !offsets.is_empty() {
                    let samples = offsets.make_contiguous();
                    samples.sort_unstable_by(f64::total_cmp);
                    sync.report.lock().unwrap().av_offset_p95_abs_ms =
                        Some(samples[(samples.len() * 95).div_ceil(100) - 1]);
                }
                return Ok(if signal == WAIT_OBJECT_0 { StreamExit::Stop } else { StreamExit::Reopen });
            }
            if signal == WAIT_FAILED {
                return Err(Error::from_thread());
            }
            if let Some(capture) = &capture {
                let count = capture_packets(capture, &mut timeline)?;
                if count > 0 {
                    received += count;
                    last_input = Instant::now();
                } else if last_input.elapsed() >= STALL_TIMEOUT {
                    return Err(Error::new(E_FAIL, "The audio input stopped delivering packets."));
                }
            }
            if let Some(packets) = packets {
                loop {
                    match packets.try_recv() {
                        Ok(packet) => {
                            received += packet.frames.len() as u64;
                            timeline.push(packet);
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            file_ended = file_clock.is_some();
                            break;
                        }
                    }
                }
            }
            let padding = output.client.GetCurrentPadding()?;
            if have_played && padding == 0 && file_clock.is_none() {
                // A late wake exhausted the safety margin. Restore full
                // buffering for this endpoint until it is reopened.
                queue_target = capacity;
                let mut report = sync.report.lock().unwrap();
                report.queue_target_frames = capacity;
                report.empty_wakes += 1;
            }
            let writable = queue_target.saturating_sub(padding);
            if writable == 0 {
                if last_output.elapsed() >= STALL_TIMEOUT {
                    return Err(Error::new(E_FAIL, "The audio output stopped consuming samples."));
                }
                continue;
            }
            last_output = Instant::now();
            timeline.history_seconds = budget.update(sync, last_output, padding);
            let fallback = host_time() + f64::from(padding) / f64::from(SAMPLE_RATE);
            let play_time =
                clock.as_ref().and_then(|clock| clock.play_time(submitted, fallback)).unwrap_or_else(|| {
                    timeline.estimated_clock = true;
                    fallback
                });
            let audio = &mut scratch[..writable as usize];
            let video_delay = sync.video_delay();
            let delay = file_clock.as_ref().map(|clock| clock.audio_delay()).or(video_delay);
            let result = timeline.render(play_time, delay, audio);
            // Tap only this source's synchronized PCM before the system mixer.
            if let Ok(tx) = sync.recorder.try_lock()
                && let Some(tx) = tx.as_ref()
            {
                let _ = tx.try_send(Packet {
                    time: play_time,
                    rate: SAMPLE_RATE,
                    frames: audio.to_vec(),
                    discontinuity: false,
                });
            }
            let buffer = render.GetBuffer(writable)?;
            if result.frames == 0 {
                render.ReleaseBuffer(writable, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            } else {
                ptr::copy_nonoverlapping(audio.as_ptr(), buffer.cast::<Stereo>(), audio.len());
                render.ReleaseBuffer(writable, 0)?;
            }
            submitted += u64::from(writable);
            let mut report = sync.report.lock().unwrap();
            report.estimated_clock |= timeline.estimated_clock;
            report.buffer_resets += std::mem::take(&mut timeline.resets);
            report.input_frames = received;
            report.played_frames += result.frames;
            if have_played && delay.is_some() && !file_ended {
                report.underrun_frames += u64::from(writable) - result.frames;
            }
            if let Some(audio) = result.delay_ms {
                report.delay_ms = Some(audio);
                if let Some(clock) = &file_clock {
                    clock.set_audio_delay(audio / 1000.0);
                }
                if let Some(video_delay) = video_delay {
                    let release_delay = file_clock.as_ref().map_or(0.0, |clock| clock.video_release_delay());
                    let video = (video_delay + release_delay) * 1000.0;
                    let offset = audio - video;
                    report.video_delay_ms = Some(video);
                    report.av_offset_ms = Some(offset);
                    report.av_offset_samples += 1;
                    if offsets.len() == 1024 {
                        offsets.pop_front();
                    }
                    offsets.push_back(offset.abs());
                }
            }
            have_played = delay.is_some() && (have_played || result.frames > 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_selected_endpoint_retries_until_monitoring_is_stopped() {
        let sync = Arc::new(AvSync::default());
        let worker =
            AudioWorker::start(Source::Endpoint("Halcyon-missing-test-endpoint".into()), sync.clone()).unwrap();
        for _ in 0..2 {
            let start = Instant::now();
            loop {
                let message = std::mem::take(&mut sync.report.lock().unwrap().error);
                if !message.is_empty() {
                    assert!(message.contains("reconnecting"), "{message}");
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "The selected endpoint was never retried");
                thread::sleep(Duration::from_millis(20));
            }
        }
        drop(worker);
        assert_eq!(sync.report.lock().unwrap().played_frames, 0);
    }
}
