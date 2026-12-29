use super::*;

pub(super) const TIMER: usize = 2;
const FADE: Duration = Duration::from_millis(500);

// Reserve each row until its own fade completes.
#[derive(Default)]
struct Overlay {
    visible: bool,
    fading_since: Option<Instant>,
}

impl Overlay {
    fn request(&mut self, show: bool, now: Instant) {
        if show {
            self.visible = true;
            self.fading_since = None;
        } else if self.visible {
            self.fading_since.get_or_insert(now);
        }
    }

    fn opacity(&self, now: Instant) -> u8 {
        let Some(start) = self.fading_since else { return 255 };
        let left = FADE.saturating_sub(now.saturating_duration_since(start));
        (255.0 * left.as_secs_f32() / FADE.as_secs_f32()).round() as u8
    }

    fn finish(&mut self, now: Instant) -> bool {
        if self.fading_since.is_some_and(|start| now.saturating_duration_since(start) >= FADE) {
            *self = Self::default();
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(super) struct Overlays {
    warning: Overlay,
    escape: Overlay,
    marker: Overlay,
    animating: bool,
}

impl Overlays {
    pub fn marker_visible(&self) -> bool {
        self.marker.visible
    }

    pub fn rows(&self) -> impl Iterator<Item = (usize, Text)> {
        [
            self.warning.visible.then_some((PERFORMANCE_HINT, Text::VfgSlow)),
            self.escape.visible.then_some((FULLSCREEN_HINT, Text::ExitFullscreenHint)),
        ]
        .into_iter()
        .flatten()
    }

    fn fading(&self) -> bool {
        self.warning.fading_since.is_some() || self.escape.fading_since.is_some() || self.marker.fading_since.is_some()
    }

    fn stop_if_idle(&mut self, window: HWND) {
        if self.animating && !self.fading() {
            unsafe {
                let _ = KillTimer(Some(window), TIMER);
            }
            self.animating = false;
        }
    }

    #[cfg(test)]
    pub fn fade_start(&self, id: usize) -> Instant {
        match id {
            PERFORMANCE_HINT => self.warning.fading_since,
            FULLSCREEN_HINT => self.escape.fading_since,
            RATE_WARNING => self.marker.fading_since,
            _ => None,
        }
        .expect("overlay must be fading")
    }

    pub fn sync(&mut self, window: HWND, warning: bool, escape: bool, marker: bool, now: Instant) {
        self.warning.request(warning, now);
        self.escape.request(escape, now);
        self.marker.request(marker, now);
        if self.animating {
            self.stop_if_idle(window);
        } else if self.fading() {
            self.animating = unsafe { SetTimer(Some(window), TIMER, 16, None) } != 0;
            if !self.animating {
                // A timer allocation failure must not strand a stale warning.
                self.warning = Overlay { visible: warning, ..Default::default() };
                self.escape = Overlay { visible: escape, ..Default::default() };
                self.marker = Overlay { visible: marker, ..Default::default() };
            }
        }
    }

    pub fn present(&self, controls: &Controls, now: Instant) {
        for (id, overlay) in
            [(PERFORMANCE_HINT, &self.warning), (FULLSCREEN_HINT, &self.escape), (RATE_WARNING, &self.marker)]
        {
            if overlay.visible {
                controls.overlay(id, overlay.opacity(now));
            }
        }
    }
}

impl App {
    pub(super) fn animate_overlays(&mut self, now: Instant) {
        // No polling playback statistics or resizing the swap chain on fade frames.
        let warning_done = self.overlays.warning.finish(now);
        let escape_done = self.overlays.escape.finish(now);
        let marker_done = self.overlays.marker.finish(now);
        if warning_done || escape_done || marker_done {
            // A minimized window skips layout, but still needs to release the timer.
            self.overlays.stop_if_idle(self.window);
            self.layout();
        } else if self.overlays.animating {
            self.overlays.present(&self.controls, now);
        }
    }
}
