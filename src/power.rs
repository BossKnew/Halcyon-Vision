use windows::Win32::{
    Foundation::{HANDLE, HWND, LPARAM},
    System::{
        Power::{
            ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, HPOWERNOTIFY, POWERBROADCAST_SETTING,
            RegisterPowerSettingNotification, SetThreadExecutionState,
        },
        SystemServices::{GUID_SESSION_DISPLAY_STATUS, PowerMonitorOff, PowerMonitorOn},
    },
    UI::WindowsAndMessaging::{
        DEVICE_NOTIFY_WINDOW_HANDLE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_POWERSETTINGCHANGE,
    },
};
use windows_core::Owned;

#[derive(Default)]
pub(crate) struct PlaybackPower {
    active: bool,
}

impl PlaybackPower {
    // Acquire and release on the thread that owns this playback session.
    pub fn set_playing(&mut self, playing: bool) {
        if self.active == playing {
            return;
        }
        let flags = if playing { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
        if unsafe { SetThreadExecutionState(flags) }.0 != 0 {
            self.active = playing;
        }
    }
}

impl Drop for PlaybackPower {
    fn drop(&mut self) {
        self.set_playing(false);
    }
}

pub(crate) fn watch_display(window: HWND) -> windows_core::Result<Owned<HPOWERNOTIFY>> {
    unsafe {
        let handle = RegisterPowerSettingNotification(
            HANDLE(window.0),
            &GUID_SESSION_DISPLAY_STATUS,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )?;
        Ok(Owned::new(handle))
    }
}

#[derive(Default)]
pub(crate) struct DisplayPower {
    off: bool,
}

impl DisplayPower {
    // For PBT_POWERSETTINGCHANGE, data is valid only during WM_POWERBROADCAST.
    pub unsafe fn resumed(&mut self, event: u32, data: LPARAM) -> bool {
        match event {
            PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => true,
            PBT_POWERSETTINGCHANGE => {
                let Some(setting) = (unsafe { (data.0 as *const POWERBROADCAST_SETTING).as_ref() }) else {
                    return false;
                };
                if setting.PowerSetting != GUID_SESSION_DISPLAY_STATUS || setting.DataLength != size_of::<u32>() as u32
                {
                    return false;
                }
                let state = unsafe { (&raw const setting.Data).cast::<u32>().read_unaligned() };
                if state == PowerMonitorOn.0 as u32 {
                    return std::mem::take(&mut self.off);
                }
                if state == PowerMonitorOff.0 as u32 {
                    self.off = true;
                }
                false
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_holds_both_idle_requests_and_releases_them_on_stop_and_drop() {
        let required = ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED;
        let previous = unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        let mut power = PlaybackPower::default();
        for _ in 0..2 {
            power.set_playing(true);
            assert_eq!(unsafe { SetThreadExecutionState(ES_CONTINUOUS | required) } & required, required);
            power.set_playing(false);
            assert_eq!((unsafe { SetThreadExecutionState(ES_CONTINUOUS) } & required).0, 0);
        }
        power.set_playing(true);
        drop(power);
        assert_eq!((unsafe { SetThreadExecutionState(ES_CONTINUOUS) } & required).0, 0);
        unsafe {
            SetThreadExecutionState(previous);
        }
    }
}
