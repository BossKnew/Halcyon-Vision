use super::{Backend, Duration, Instant, Settings, Snapshot, Upscaler};
use crate::{
    fallbacks::{FallbackLog, Reason},
    gpu::{SPATIAL, VSR},
};

const WARMUP: Duration = Duration::from_secs(2); // Flush the two-second FPS window after loading.
const MIN_DURATION: Duration = Duration::from_secs(5);
const VISIBLE: Duration = Duration::from_secs(5);
const RECOVERY: Duration = Duration::from_secs(5);
const MAX_GAP: Duration = Duration::from_secs(1); // Worker publishes every 250 ms.
const MIN_DELIVERY: f64 = 0.95;

struct Episode {
    reason: Reason,
    since: Instant,
    reported: bool,
}

// One loss of output cadence can change cause without opening a new incident.
// Unknown samples cannot prove either sustained loss or sustained recovery.
enum Delivery {
    Unknown,
    // A full interval can arrive on time before the rolling meter catches up.
    // Only a confirmed reading may actually switch the indicator off.
    OnPace { confirmed: bool },
    Limited(Reason),
}

#[derive(Default)]
enum Performance {
    #[default]
    Normal,
    Pending {
        since: Instant,
        reason: Reason,
    },
    Limited {
        healthy_since: Option<Instant>,
    },
}

impl Performance {
    // Only the transition into a confirmed incident creates a toast/history row.
    fn observe(&mut self, at: Instant, delivery: Delivery) -> Option<Reason> {
        match (&mut *self, delivery) {
            (Self::Limited { healthy_since }, Delivery::OnPace { confirmed }) => {
                let elapsed = at.duration_since(*healthy_since.get_or_insert(at));
                if confirmed && elapsed >= RECOVERY {
                    *self = Self::Normal;
                }
            }
            (Self::Limited { healthy_since }, _) => *healthy_since = None,
            (Self::Normal, Delivery::Limited(reason)) => *self = Self::Pending { since: at, reason },
            (Self::Pending { since, reason }, Delivery::Limited(current)) => {
                if current != *reason {
                    *reason = Reason::Shortfall;
                }
                if at.duration_since(*since) >= MIN_DURATION {
                    let confirmed = *reason;
                    *self = Self::Limited { healthy_since: None };
                    return Some(confirmed);
                }
            }
            (_, Delivery::Unknown | Delivery::OnPace { .. }) => *self = Self::Normal,
        }
        None
    }
}

struct Sample {
    at: Instant,
    epoch: u64,
    output_epoch: u64,
    unique: u64,
    settings: Settings,
    backend: Option<Backend>,
    pairs: u64,
    presented: u64,
    displayed: u64,
    audio: Option<(u64, u64)>,
}

#[derive(Default)]
pub(super) struct Notice {
    pub history: FallbackLog,
    previous: Option<Sample>,
    ready: Option<Instant>,
    episodes: Vec<Episode>,
    performance: Performance,
    until: Option<Instant>,
}

// Compare the requested controls with the renderer, excluding presentation-only
// settings such as language, theme and the dashboard's visibility.
pub(super) fn same_target(a: Settings, b: Settings) -> bool {
    a.active_backend() == b.active_backend()
        && a.selected_multiplier() == b.selected_multiplier()
        && a.quality == b.quality
        && a.memc_preset == b.memc_preset
        && a.vfg_performance == b.vfg_performance
        && a.flow == b.flow
        && a.flow_overlay == b.flow_overlay
        && a.hud == b.hud
        && a.dedup == b.dedup
        && a.display_sync == b.display_sync
        && a.video == b.video
        && a.neural_rendering == b.neural_rendering
        && a.nr_model() == b.nr_model()
}

impl Notice {
    pub fn visible(&self) -> bool {
        self.until.is_some()
    }
    pub fn limited(&self) -> bool {
        matches!(self.performance, Performance::Limited { .. })
    }

    pub fn interrupt(&mut self) {
        self.previous = None;
        self.ready = None;
        self.episodes.retain(|e| e.reported);
        self.performance = Performance::Normal;
        self.until = None;
    }

    pub fn update(&mut self, now: Instant, playing: bool, cfg: Settings, s: &Snapshot) -> bool {
        let before = (self.visible(), self.limited());
        if self.until.is_some_and(|end| now >= end) {
            self.until = None;
        }
        if playing && s.applied_settings.is_some_and(|a| same_target(a, cfg)) {
            if let Some(at) = s.sampled_at
                && now.saturating_duration_since(at) <= MAX_GAP
            {
                self.observe(now, at, cfg, s);
            }
        } else {
            self.interrupt();
        }
        before != (self.visible(), self.limited())
    }

    fn observe(&mut self, now: Instant, at: Instant, cfg: Settings, s: &Snapshot) {
        // UI ticks can read the same worker snapshot several times. They may
        // expire a toast, but can never prove a longer episode.
        if self.previous.as_ref().is_some_and(|p| at <= p.at) {
            return;
        }
        let current = Sample {
            at,
            epoch: s.playback_epoch,
            output_epoch: s.output_epoch,
            unique: s.unique,
            settings: cfg,
            backend: s.active_backend,
            pairs: s.interpolation_pairs,
            presented: s.presented,
            displayed: s.displayed,
            audio: s.audio.as_ref().map(|a| (a.played_frames, a.underrun_frames)),
        };
        if let Some(p) = &self.previous {
            if !same_target(p.settings, cfg) || p.epoch != s.playback_epoch {
                self.interrupt();
            } else if p.backend != s.active_backend || at.duration_since(p.at) > MAX_GAP {
                // A data gap breaks pending timers but cannot prove recovery.
                self.ready = None;
                self.episodes.retain(|e| e.reported);
                self.previous = None;
            }
        }
        let usable = cfg.generation_enabled
            && s.requested_multiplier == cfg.selected_multiplier()
            && (s.active_backend == Some(cfg.backend) || !s.backend_error.is_empty());
        let warmed = usable && at.duration_since(*self.ready.get_or_insert(at)) >= WARMUP;
        if !usable {
            self.ready = None;
        }

        let previous = self.previous.as_ref();
        let delivery = previous.filter(|_| warmed).map_or(Delivery::Unknown, |p| current.delivery(p, s));
        if let Some(reason) = self.performance.observe(at, delivery) {
            self.history.hit(reason);
            self.until = Some(now + VISIBLE);
        }
        let silent = previous.is_some_and(|p| current.audio_dropouts(p));
        if !self.limited() {
            self.until = None;
        }
        let video = &s.rtx_video;
        let showing = s.presented > 0;
        // These are live, observable effects. Cumulative diagnostics (resource
        // waits, clock estimates, individual missed frames...) never enter here.
        let effects = [
            (Reason::Vrr, showing && s.vrr_unavailable()),
            (Reason::Sdr, showing && s.source.is_some_and(|f| f.is_hdr()) && !video.output_hdr),
            (
                Reason::Hdr,
                showing
                    && video.hdr_requested
                    && !video.output_hdr
                    && (!video.display_hdr || !video.hdr_error.is_empty()),
            ),
            (Reason::Vsr, showing && video.vsr_requested && !video.vsr_error.is_empty() && s.video_effects & VSR == 0),
            (
                Reason::Spatial,
                showing
                    && s.spatial_video.filter != Upscaler::Off
                    && !s.spatial_video.error.is_empty()
                    && s.video_effects & SPATIAL == 0,
            ),
            (Reason::Nr, showing && cfg.neural_rendering && s.nr_model.is_none() && !s.nr_error.is_empty()),
            (Reason::Flow, showing && cfg.flow_overlay && !s.flow_active && !s.flow_error.is_empty()),
            (Reason::Audio, s.audio.as_ref().is_some_and(|a| !a.error.is_empty())),
            (Reason::AudioFill, silent),
        ];
        self.previous = Some(current);
        self.episodes.retain(|e| effects.contains(&(e.reason, true)));
        for (reason, active) in effects {
            if !active {
                continue;
            }
            if let Some(e) = self.episodes.iter_mut().find(|e| e.reason == reason) {
                if !e.reported && at.duration_since(e.since) >= MIN_DURATION {
                    e.reported = true;
                    self.history.hit(reason);
                }
            } else {
                self.episodes.push(Episode { reason, since: at, reported: false });
            }
        }
    }
}

impl Sample {
    fn delivery(&self, p: &Self, s: &Snapshot) -> Delivery {
        if self.pairs <= p.pairs || !s.target_fps.is_finite() || s.target_fps <= 0.0 {
            return Delivery::Unknown;
        }
        let (fps, _, estimated) = s.live_output;
        let threshold = s.target_fps * MIN_DELIVERY;
        let refresh = s.simulated_display_hz.or(s.monitor_hz);
        let capped = refresh.is_some_and(|hz| hz > 0.0 && hz < threshold);
        // If fresh moving input keeps arriving but the output stops entirely,
        // the FPS window eventually goes empty. Do not mistake this for recovery.
        let stalled = self.presented > 0 && self.presented == p.presented;
        if !capped && !stalled {
            let frames = if estimated {
                self.presented.saturating_sub(p.presented)
            } else {
                self.displayed.saturating_sub(p.displayed)
            };
            let due = s.target_fps * self.at.duration_since(p.at).as_secs_f64();
            // The first FPS reading after a cut may cover only a few frames.
            // The pair straddling the cut deliberately has no generated frames.
            // Check the entire worker interval against its eligible output.
            let cut =
                self.output_epoch != p.output_epoch && self.unique.saturating_sub(p.unique) > self.pairs - p.pairs;
            let skipped = if cut { s.requested_multiplier.saturating_sub(1) } else { 0 };
            let batch = if estimated && self.backend == Some(Backend::Xess) { s.requested_multiplier } else { 1 };
            let recent = frames > 0 && frames as f64 + f64::from(batch) >= (due - f64::from(skipped)) * MIN_DELIVERY;
            if cut && recent {
                return Delivery::OnPace { confirmed: false };
            }
            let Some(fps) = fps.filter(|f| f.is_finite()) else {
                return Delivery::Unknown;
            };
            // A rolling average alone can hide a new stall or a recovery.
            if fps >= threshold {
                return if recent { Delivery::OnPace { confirmed: true } } else { Delivery::Unknown };
            }
            if recent && frames as f64 >= due.round() {
                return Delivery::OnPace { confirmed: false };
            }
        }
        Delivery::Limited(if self.backend.is_none() && !s.backend_error.is_empty() {
            Reason::Backend
        } else if capped {
            Reason::Refresh
        } else {
            Reason::Shortfall
        })
    }

    fn audio_dropouts(&self, p: &Self) -> bool {
        let (Some((played, missing)), Some((before, lost))) = (self.audio, p.audio) else {
            return false;
        };
        let gap = missing.saturating_sub(lost);
        // Only count newly substituted silence exceeding 5% of this interval.
        gap > 0 && gap * 19 > played.saturating_sub(before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::AudioReport,
        gpu::{VrrMode, VrrStatus},
        settings::DisplaySync,
    };

    fn stream(cfg: Settings) -> Snapshot {
        Snapshot {
            applied_settings: Some(cfg),
            active_backend: cfg.active_backend(),
            requested_multiplier: cfg.selected_multiplier(),
            target_fps: 60.0,
            live_output: (Some(30.0), Some(16.01), true),
            ..Snapshot::default()
        }
    }

    fn tick(n: &mut Notice, s: &mut Snapshot, cfg: Settings, at: Instant) {
        s.sampled_at = Some(at);
        s.interpolation_pairs += 15;
        s.presented += 15;
        n.update(at, true, cfg, s);
    }

    #[test]
    fn display_sync_policy_and_fallback_never_trigger_performance_indicators() {
        for display_sync in [DisplaySync::Vsync, DisplaySync::Vrr] {
            let cfg = Settings { generation_enabled: false, display_sync, ..Settings::default() };
            let (mut n, mut s) = (Notice::default(), stream(cfg));
            let start = Instant::now();
            for (i, mode) in
                [Some(VrrMode::Fullscreen), Some(VrrMode::WindowedAndFullscreen), Some(VrrMode::Disabled), None]
                    .into_iter()
                    .enumerate()
            {
                s.driver_vrr = Some(VrrStatus {
                    mode,
                    supported: Some(true),
                    possible: true,
                    requested: true,
                    active: mode.is_none(),
                });
                for step in 0..4 {
                    s.fullscreen = step % 2 == 0;
                    s.tearing_supported = step < 2;
                    tick(&mut n, &mut s, cfg, start + Duration::from_millis((i as u64 * 4 + step) * 500));
                    assert!(!n.limited() && !n.visible());
                }
            }
        }
    }

    #[test]
    fn cold_start_and_noisy_diagnostics_at_target_never_surface() {
        let cfg = Settings::simulation();
        let (mut n, mut s) = (Notice::default(), stream(cfg));
        let start = Instant::now();
        for i in 0..60 {
            s.active_backend = (i >= 20).then_some(cfg.backend);
            if i == 33 {
                s.live_output.0 = Some(60.69);
            }
            for r in [
                Reason::FileCost,
                Reason::Late,
                Reason::FileLate,
                Reason::BusyGeneration,
                Reason::BusyDisplay,
                Reason::AudioReset,
                Reason::AudioClock,
            ] {
                s.fallbacks.hit(r);
            }
            s.audio = Some(AudioReport { estimated_clock: true, buffer_resets: 2341 + i, ..Default::default() });
            tick(&mut n, &mut s, cfg, start + Duration::from_millis(i * 500));
            assert!(!n.visible());
        }
        assert_eq!(n.history.entries().count(), 0);
    }

    #[test]
    fn toast_expires_once_but_icon_stays_until_five_healthy_seconds_then_rearms() {
        for backend in Backend::ALL {
            let cfg = Settings { backend, ..Settings::simulation() };
            let (mut n, mut s) = (Notice::default(), stream(cfg));
            let start = Instant::now();
            for i in 0..=67 {
                let at = start + Duration::from_millis(i * 500);
                // A single healthy interval and then a 4.5 s respite are both
                // insufficient to clear the icon or allow another toast.
                let healthy = i == 17 || (26..=35).contains(&i) || (40..=50).contains(&i);
                s.live_output.0 = Some(if healthy { 57.0 } else { 30.0 });
                if healthy {
                    s.presented += 14;
                }
                tick(&mut n, &mut s, cfg, at);
                assert_eq!(n.visible(), (14..24).contains(&i) || (61..71).contains(&i), "toast step {i}");
                assert_eq!(n.limited(), (14..50).contains(&i) || i >= 61, "icon step {i}");
                if matches!(i, 13 | 23 | 49 | 60) {
                    n.update(at + Duration::from_millis(499), true, cfg, &s);
                    assert_eq!(n.visible(), i == 23);
                    assert_eq!(n.limited(), i == 23 || i == 49);
                }
                if i < 14 {
                    assert_eq!(n.history.entries().count(), 0);
                }
            }
            assert_eq!(n.history.entries().collect::<Vec<_>>(), [(Reason::Shortfall, 2)]);
        }
    }

    #[test]
    fn missing_data_still_frames_and_a_new_cause_cannot_clear_or_repeat_a_live_warning() {
        let cfg = Settings::simulation();
        let (mut n, mut s) = (Notice::default(), stream(cfg));
        let start = Instant::now();
        for i in 0..=82 {
            let at = start + Duration::from_millis(i * 500);
            s.simulated_display_hz = (20..=31).contains(&i).then_some(30.0);
            s.live_output.0 = (i != 51).then_some(if i >= 20 { 60.0 } else { 30.0 });
            if i >= 20 {
                s.presented += 15;
            }
            if i == 41 {
                s.interpolation_pairs -= 15;
            }
            if (60..=62).contains(&i) {
                n.update(at, true, cfg, &s);
            } else {
                tick(&mut n, &mut s, cfg, at);
            }
            assert_eq!(n.visible(), (14..24).contains(&i), "step {i}");
            assert_eq!(n.limited(), (14..77).contains(&i), "step {i}");
        }
        assert_eq!(n.history.entries().collect::<Vec<_>>(), [(Reason::Shortfall, 1)]);
    }

    #[test]
    fn healthy_rolling_average_cannot_hide_a_fresh_stall_and_display_receipts_take_priority() {
        let cfg = Settings::simulation();
        let (mut n, mut s) = (Notice::default(), stream(cfg));
        let start = Instant::now();
        for i in 0..=40 {
            let at = start + Duration::from_millis(i * 500);
            s.sampled_at = Some(at);
            s.interpolation_pairs += 15;
            s.presented += 30;
            if i > 14 && i != 25 {
                s.displayed += 30;
            } else {
                s.displayed += 15;
            }
            s.live_output = (Some(if i > 14 { 60.0 } else { 30.0 }), None, false);
            n.update(at, true, cfg, &s);
            assert_eq!(n.limited(), (14..36).contains(&i), "step {i}");
        }
        assert_eq!(n.history.entries().count(), 1);
    }

    #[test]
    fn output_stall_with_moving_input_is_detected_and_playback_changes_clear_the_icon() {
        for reset in 0..4 {
            let mut cfg = Settings::simulation();
            let (mut n, mut s) = (Notice::default(), stream(cfg));
            let start = Instant::now();
            s.presented = 1;
            s.live_output = (None, None, false);
            for i in 0..=26 {
                let at = start + Duration::from_millis(i * 500);
                s.interpolation_pairs += 15;
                s.sampled_at = Some(at);
                n.update(at, true, cfg, &s);
                assert_eq!(n.limited(), i >= 14);
            }
            match reset {
                0 => cfg.generation_enabled = false,
                1 => cfg.multiplier = 4,
                2 => s.playback_epoch += 1,
                _ => (),
            }
            let at = start + Duration::from_secs(14);
            s.sampled_at = Some(at);
            n.update(at, reset != 3, cfg, &s);
            assert!(!n.limited() && !n.visible());
            assert_eq!(n.history.entries().count(), 1);
        }
    }

    #[test]
    fn timely_counts_alone_cannot_clear_the_icon_while_the_rate_is_low() {
        let cfg = Settings::simulation();
        let (mut n, mut s) = (Notice::default(), stream(cfg));
        let start = Instant::now();
        for i in 0..=35 {
            if i >= 15 {
                s.presented += 15;
            }
            tick(&mut n, &mut s, cfg, start + Duration::from_millis(i * 500));
            assert_eq!(n.limited(), i >= 14);
        }
    }

    #[test]
    fn scene_cuts_do_not_mask_truncate_or_replay_a_sustained_warning() {
        let cfg = Settings::simulation();
        let (mut n, mut s) = (Notice::default(), stream(cfg));
        let start = Instant::now();
        for i in 0..=50 {
            if matches!(i, 8 | 19 | 26) {
                s.output_epoch += 1;
            }
            tick(&mut n, &mut s, cfg, start + Duration::from_millis(i * 500));
            assert_eq!(n.visible(), (14..24).contains(&i), "step {i}");
        }
        assert_eq!(n.history.entries().collect::<Vec<_>>(), [(Reason::Shortfall, 1)]);
    }

    #[test]
    fn a_cut_only_preserves_recovery_when_eligible_frames_really_arrive() {
        for lost in [1, 10] {
            let cfg = Settings::simulation();
            let (mut n, mut s) = (Notice::default(), stream(cfg));
            let start = Instant::now();
            for i in 0..=35 {
                s.unique += 15;
                s.live_output.0 = Some(if i < 15 { 30.0 } else { 60.0 });
                if i >= 15 {
                    s.presented += 15;
                }
                if i == 20 {
                    s.output_epoch += 1;
                    s.interpolation_pairs -= 1;
                    s.presented -= lost;
                    s.live_output.0 = Some(54.0);
                } else if i == 21 {
                    // All 30 arrived in this interval. The first short rate
                    // window still includes the skipped interpolation.
                    s.live_output.0 = Some(55.9);
                }
                tick(&mut n, &mut s, cfg, start + Duration::from_millis(i * 500));
                let clear = if lost == 1 { 25 } else { 31 };
                assert_eq!(n.limited(), (14..clear).contains(&i), "lost {lost} step {i}");
            }
        }
    }

    #[test]
    fn separate_dips_and_rolling_average_tails_do_not_add_up() {
        let cfg = Settings::simulation();
        let (mut n, mut s) = (Notice::default(), stream(cfg));
        let start = Instant::now();
        for i in 0..=50 {
            // The newest half second is healthy every five seconds, even
            // though the two-second FPS still includes the preceding dip.
            if i % 10 == 0 {
                s.presented += 15;
            }
            tick(&mut n, &mut s, cfg, start + Duration::from_millis(i * 500));
            assert!(!n.visible());
        }
        assert_eq!(n.history.entries().count(), 0);
    }

    #[test]
    fn switches_pause_seek_stills_and_stale_samples_restart_observation() {
        let mut cfg = Settings::simulation();
        let (mut n, mut s) = (Notice::default(), stream(cfg));
        let start = Instant::now();
        for i in 0..=77 {
            let at = start + Duration::from_millis(i * 500);
            match i {
                12 => cfg.multiplier = 4,
                15 => {
                    s.applied_settings = Some(cfg);
                    s.requested_multiplier = 4;
                }
                27 => {
                    cfg.backend = Backend::Xess;
                    s = stream(cfg);
                }
                39 => s.playback_epoch += 1,
                51 => {
                    n.update(at, false, cfg, &s);
                    continue;
                }
                63..=67 => {
                    n.update(at, true, cfg, &s);
                }
                76 => s.interpolation_pairs -= 15,
                _ => {}
            }
            if !(63..=67).contains(&i) {
                tick(&mut n, &mut s, cfg, at);
            }
            assert!(!n.visible(), "step {i}");
        }
        assert_eq!(n.history.entries().count(), 0);
    }

    #[test]
    fn display_limit_and_failed_provider_need_persistent_impact_on_moving_content() {
        for reason in [Reason::Refresh, Reason::Backend] {
            let cfg = Settings::simulation();
            let (mut n, mut s) = (Notice::default(), stream(cfg));
            if reason == Reason::Refresh {
                s.simulated_display_hz = Some(30.0);
                s.live_output.0 = Some(60.0);
            } else {
                s.active_backend = None;
                s.backend_error = "unavailable".into();
            }
            let start = Instant::now();
            for i in 0..=23 {
                if i < 13 {
                    s.interpolation_pairs = 0;
                }
                tick(&mut n, &mut s, cfg, start + Duration::from_millis(i * 500));
                assert_eq!(n.visible(), i == 23);
            }
            assert_eq!(n.history.entries().collect::<Vec<_>>(), [(reason, 1)]);
            n.interrupt();
            assert!(!n.visible() && n.history.entries().count() == 1);
        }
    }

    #[test]
    fn visible_feature_loss_and_audible_gaps_are_independent_of_generation() {
        let cfg = Settings { generation_enabled: false, display_sync: DisplaySync::Vrr, ..Settings::default() };
        let (mut n, mut s) = (Notice::default(), stream(cfg));
        s.tearing_supported = false;
        s.display_sync = Some(DisplaySync::Vsync);
        let start = Instant::now();
        s.audio = Some(AudioReport::default());
        for i in 0..=23 {
            s.rtx_video.hdr_requested = (2..10).contains(&i) || i >= 14;
            let a = s.audio.as_mut().unwrap();
            a.played_frames += 21500;
            a.underrun_frames += if i >= 13 { 2500 } else { 10 };
            tick(&mut n, &mut s, cfg, start + Duration::from_millis(i * 500));
            assert!(!n.limited() && !n.visible());
            let rows = n.history.entries().collect::<Vec<_>>();
            assert_eq!(rows.contains(&(Reason::Vrr, 1)), i >= 10);
            assert_eq!(rows.contains(&(Reason::AudioFill, 1)), i >= 23);
            assert!(!rows.contains(&(Reason::Hdr, 1)));
        }
    }
}
