#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod capture;
mod capture_settings;
mod counter;
mod dialog;
mod fallbacks;
mod file_playback;
mod gpu;
mod i18n;
mod latency_trace;
mod ngu;
mod pipeline;
mod power;
mod recording;
mod remote;
mod settings;
mod simulation;
mod statistics;
mod storage;
mod ui;
mod video;

const BOOST_VERSION: &str = "1.2";

/// Null-terminated UTF-16 for Win32, including paths that aren't valid Unicode.
fn wide(value: &(impl AsRef<std::ffi::OsStr> + ?Sized)) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.as_ref().encode_wide().chain([0]).collect()
}

#[test]
fn wide_preserves_windows_paths_and_terminates_text() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
    let path = PathBuf::from(OsString::from_wide(&[0x61, 0xd800, 0x62]));
    assert_eq!(wide(&path), [0x61, 0xd800, 0x62, 0]);
    assert_eq!(wide("影片"), [0x5f71, 0x7247, 0]);
    assert_eq!(wide(""), [0]);
}

fn main() {
    let started = std::time::Instant::now();
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(dialog::PICKER_MODE)) {
        std::process::exit(dialog::run_picker());
    }
    if let Err(error) = ui::run(started) {
        ui::show_startup_error(&error);
        std::process::exit(1);
    }
}
