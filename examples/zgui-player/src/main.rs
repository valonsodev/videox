#![recursion_limit = "256"]
mod preview;

use preview::Preview;
use std::{
    path::Path as FsPath,
    sync::{Arc, Mutex, Weak, mpsc},
    time::{Duration, Instant},
};
use videox::{
    AudioTrackId, DecodePath, Event, Feedback, MediaInfoExt, PlaybackStats, Player,
    PresentationTiming, Quality, Selection, SubtitleTrackId, Track,
};
use videox_examples::{output, url};
use videox_wgpu::wgpu30::{Output, wgpu as w};
use zgui::prelude::*;
use zgui::reactive::{LocalStorage, RenderEffect, StoredValue};
use zgui::surface::{SurfaceEvent, SurfaceHandle};
use zgui::view::view::Either;
use zgui_render_wgpu::{Gpu, PresentPacing, SharedGraphics};

const SPEEDS: [f64; 7] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

const ICON_PLAY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M7.5 5.3C7.5 4.5 8.4 4.0 9.1 4.4L19.4 11.1C20.0 11.5 20.0 12.5 19.4 12.9L9.1 19.6C8.4 20.0 7.5 19.5 7.5 18.7Z" fill="currentColor"/></svg>"##;
const ICON_PAUSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="6" y="4.5" width="4.2" height="15" rx="1.4" fill="currentColor"/><rect x="13.8" y="4.5" width="4.2" height="15" rx="1.4" fill="currentColor"/></svg>"##;
const ICON_REPLAY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5"/></svg>"##;
const ICON_PREV: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="5" y="5.5" width="2.2" height="13" rx="1" fill="currentColor"/><path d="M18.2 6.2c0-.7-.8-1.1-1.4-.7L8.8 11.3c-.5.3-.5 1.1 0 1.4l8 5.8c.6.4 1.4 0 1.4-.7Z" fill="currentColor"/></svg>"##;
const ICON_NEXT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="16.8" y="5.5" width="2.2" height="13" rx="1" fill="currentColor"/><path d="M5.8 6.2c0-.7.8-1.1 1.4-.7l8 5.8c.5.3.5 1.1 0 1.4l-8 5.8c-.6.4-1.4 0-1.4-.7Z" fill="currentColor"/></svg>"##;
const ICON_LOOP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M17 2l4 4-4 4"/><path d="M3 11v-1a4 4 0 0 1 4-4h14"/><path d="M7 22l-4-4 4-4"/><path d="M21 13v1a4 4 0 0 1-4 4H3"/></svg>"##;
const ICON_VOL_HIGH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5L6 9H3v6h3l5 4V5z" fill="currentColor" stroke="none"/><path d="M15.5 8.5a5 5 0 0 1 0 7"/><path d="M18.8 5.8a9 9 0 0 1 0 12.4"/></svg>"##;
const ICON_VOL_LOW: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5L6 9H3v6h3l5 4V5z" fill="currentColor" stroke="none"/><path d="M15.5 8.5a5 5 0 0 1 0 7"/></svg>"##;
const ICON_VOL_MUTE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5L6 9H3v6h3l5 4V5z" fill="currentColor" stroke="none"/><path d="M21 9l-6 6"/><path d="M15 9l6 6"/></svg>"##;
const ICON_TRACKS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><line x1="4" y1="7" x2="20" y2="7"/><line x1="4" y1="12" x2="20" y2="12"/><line x1="4" y1="17" x2="14" y2="17"/><circle cx="9" cy="7" r="2" fill="currentColor" stroke="none"/><circle cx="15" cy="12" r="2" fill="currentColor" stroke="none"/></svg>"##;
const ICON_CHECK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12.5l4.5 4.5L19 7.5"/></svg>"##;
const ICON_CHEVRON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="M6 14.5l6-6 6 6"/></svg>"##;
const ICON_FS_ENTER: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M4 9V4h5"/><path d="M20 9V4h-5"/><path d="M4 15v5h5"/><path d="M20 15v5h-5"/></svg>"##;
const ICON_FS_EXIT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M9 4v5H4"/><path d="M15 4v5h5"/><path d="M9 20v-5H4"/><path d="M15 20v-5h5"/></svg>"##;

#[derive(Default)]
struct Display {
    surface: Option<Weak<dyn zgui_platform::Surface>>,
    offered: Option<u64>,
    submitted: Option<(u64, Instant)>,
    committed_refresh: Option<Instant>,
    pending_refresh: Option<Instant>,
}

impl Display {
    fn next_refresh(
        &self,
        s: &dyn zgui_platform::Surface,
        now: Instant,
    ) -> (Duration, Option<Instant>) {
        let snapshot = s.presentation_timing().unwrap_or_default();
        let refresh = snapshot
            .interval
            .unwrap_or_else(|| zgui_platform::refresh_interval(s.refresh_rate_millihertz()));
        let predicted = snapshot.refresh_after(now).map(|mut next| {
            // If a prior commit already occupies `next` (for example while
            // composing ahead into a held frame during a press, or right before
            // scanout), this frame cannot display until the following refresh.
            if let Some(committed) = self.committed_refresh
                && next <= committed + refresh / 2
            {
                next += refresh;
            }
            next
        });
        (refresh, predicted)
    }

    fn before_present(&mut self) {
        let now = Instant::now();
        let target = self.pending_refresh.take().or_else(|| {
            let s = self.surface.as_ref().and_then(Weak::upgrade)?;
            self.next_refresh(s.as_ref(), now).1
        });
        if let Some(target) = target {
            self.committed_refresh = Some(target);
        }
        if let Some(id) = self.offered.take() {
            self.submitted = Some((id, now));
        }
    }

    fn timing(&mut self, player: &mut Player) -> PresentationTiming {
        let Some(s) = self.surface.as_ref().and_then(Weak::upgrade) else {
            return Default::default();
        };
        let now = Instant::now();
        let snapshot = s.presentation_timing().unwrap_or_default();
        if let (Some((id, sent)), Some(presented)) = (self.submitted, snapshot.last_presented)
            && s.reports_presentation()
            && presented >= sent
        {
            player.report_presented(Feedback { id, presented });
            self.submitted = None;
        }
        let (refresh, predicted) = self.next_refresh(s.as_ref(), now);
        self.pending_refresh = predicted;
        PresentationTiming { refresh, predicted }
    }
}

#[derive(Clone, PartialEq)]
struct MediaMeta {
    format: String,
    video_codec: String,
    video_width: u32,
    video_height: u32,
    video_depth: i32,
    sar_num: i32,
    sar_den: i32,
    rotation: i32,
    duration: Option<f64>,
    seekable: bool,
    aspect: f32,
    audio_tracks: Vec<(AudioTrackId, String)>,
    subtitle_tracks: Vec<(SubtitleTrackId, String)>,
    chapters: Vec<(usize, i64, String, String)>,
    variants: Vec<(videox::VideoTrackId, String)>,
}

impl MediaMeta {
    fn from_player(player: &Player) -> Self {
        let info = player.info();
        let selection = player.selection();
        let video = info
            .track(selection.video)
            .or_else(|| info.video_tracks().next().map(|(_, t)| t));
        let aspect = video.and_then(Track::display_aspect).unwrap_or(16.0 / 9.0);
        let audio_tracks = info
            .audio_tracks()
            .enumerate()
            .map(|(i, (id, t))| (id, track_label(t, i)))
            .collect();
        let subtitle_tracks = info
            .subtitle_tracks()
            .enumerate()
            .map(|(i, (id, t))| (id, track_label(t, i)))
            .collect();
        let chapters = info
            .chapters
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let title = if c.title.trim().is_empty() {
                    format!("Chapter {}", i + 1)
                } else {
                    c.title.clone()
                };
                (i, c.start, title, format_time(c.start.max(0) as f64 / 1e6))
            })
            .collect();
        let variants = player
            .variants()
            .into_iter()
            .map(|v| (v.track, format_bitrate(v.bitrate)))
            .collect();
        Self {
            format: info.format.clone(),
            video_codec: video.map(|v| v.codec.clone()).unwrap_or_default(),
            video_width: video.map(|v| v.width).unwrap_or(0),
            video_height: video.map(|v| v.height).unwrap_or(0),
            video_depth: video.map(|v| v.depth).unwrap_or(0),
            sar_num: video.map(|v| v.sar_num).unwrap_or(1),
            sar_den: video.map(|v| v.sar_den).unwrap_or(1),
            rotation: video.map(|v| v.rotation).unwrap_or(0),
            duration: info.duration.filter(|&d| d > 0).map(|d| d as f64 / 1e6),
            seekable: info.seekable,
            aspect,
            audio_tracks,
            subtitle_tracks,
            chapters,
            variants,
        }
    }
}

#[derive(Default)]
struct ScrubTracker {
    in_flight: Option<Instant>,
    last_target: Option<f64>,
    pending: Option<f64>,
}

#[derive(Clone, Copy)]
struct Controller {
    preview: Preview,
    player: StoredValue<Player, LocalStorage>,
    device: StoredValue<Option<Arc<videox::Device>>, LocalStorage>,
    wake_cb: StoredValue<Arc<dyn Fn() + Send + Sync>, LocalStorage>,
    output_size: StoredValue<Option<(u32, u32)>, LocalStorage>,
    meta: RwSignal<MediaMeta>,
    source_name: RwSignal<String>,
    tick: RwSignal<u64>,
    playing: RwSignal<bool>,
    ended: RwSignal<bool>,
    position: RwSignal<f64>,
    scrubbing: RwSignal<Option<f64>>,
    scrub_resume: RwSignal<bool>,
    scrub_tracker: StoredValue<ScrubTracker, LocalStorage>,
    volume: RwSignal<f32>,
    last_volume: RwSignal<f32>,
    speed: RwSignal<f64>,
    loop_enabled: RwSignal<bool>,
    sub_delay_ms: RwSignal<i64>,
    external_sub: RwSignal<Option<String>>,
    selection: RwSignal<Selection>,
    quality: RwSignal<Quality>,
    path: RwSignal<Option<DecodePath>>,
    dropped: RwSignal<u64>,
    stats_open: RwSignal<bool>,
    stats_snapshot: RwSignal<PlaybackStats>,
    last_stats_at: StoredValue<Instant, LocalStorage>,
    menu_open: RwSignal<bool>,
    notice: RwSignal<Option<(Instant, String)>>,
}

impl Controller {
    fn wake(self) {
        self.tick.update(|n| *n += 1);
    }

    fn show_notice(self, message: impl Into<String>) {
        self.notice.set(Some((
            Instant::now() + Duration::from_millis(2200),
            message.into(),
        )));
    }

    fn clear_expired_notice(self) {
        if let Some((until, _)) = self.notice.get_untracked()
            && Instant::now() >= until
        {
            self.notice.set(None);
        }
    }

    fn toggle_play(self) {
        if self.scrubbing.get_untracked().is_some() {
            self.scrub_resume.update(|r| *r = !*r);
            return;
        }
        let Some((is_playing, is_ended, pos)) = self.player.try_update_value(|p| {
            if p.playing() {
                p.pause();
            } else {
                p.play();
            }
            (p.playing(), p.ended(), p.position().as_secs_f64())
        }) else {
            return;
        };
        self.playing.set(is_playing);
        self.ended.set(is_ended);
        self.position.set(pos);
        self.wake();
    }

    fn clamp_pos(self, secs: f64) -> Option<f64> {
        let meta = self.meta.get_untracked();
        if !meta.seekable {
            return None;
        }
        Some(match meta.duration {
            Some(dur) => secs.clamp(0.0, dur),
            None => secs.max(0.0),
        })
    }

    fn seek_to(self, secs: f64) {
        let Some(clamped) = self.clamp_pos(secs) else {
            return;
        };
        let ok = self
            .player
            .try_update_value(|p| p.seek(Duration::from_secs_f64(clamped)).is_ok())
            .unwrap_or(false);
        if ok {
            self.ended.set(false);
            self.position.set(clamped);
            self.wake();
        }
    }

    fn seek_by(self, delta: f64) {
        let base = self
            .scrubbing
            .get_untracked()
            .unwrap_or_else(|| self.position.get_untracked());
        self.seek_to(base + delta);
    }

    fn seek_fraction(self, fraction: f64) {
        if let Some(dur) = self.meta.get_untracked().duration {
            self.seek_to(dur * fraction.clamp(0.0, 1.0));
        }
    }

    fn step_forward(self) {
        let Some((is_playing, is_ended)) = self.player.try_update_value(|p| {
            p.step_forward();
            (p.playing(), p.ended())
        }) else {
            return;
        };
        self.playing.set(is_playing);
        self.ended.set(is_ended);
        self.wake();
    }

    fn step_backward(self) {
        let Some((ok, is_playing, pos)) = self.player.try_update_value(|p| {
            let ok = p.step_backward().is_ok();
            (ok, p.playing(), p.position().as_secs_f64())
        }) else {
            return;
        };
        if ok {
            self.playing.set(is_playing);
            self.ended.set(false);
            self.position.set(pos);
            self.wake();
        }
    }

    fn begin_scrub(self, secs: f64) {
        let Some(target) = self.clamp_pos(secs) else {
            return;
        };
        let was_playing = self
            .player
            .try_update_value(|p| {
                let playing = p.playing();
                if playing {
                    p.pause();
                }
                let _ = p.seek(Duration::from_secs_f64(target));
                playing
            })
            .unwrap_or(false);
        self.scrub_resume.set(was_playing);
        self.playing.set(false);
        self.ended.set(false);
        self.scrubbing.set(Some(target));
        self.position.set(target);
        self.scrub_tracker.set_value(ScrubTracker {
            in_flight: Some(Instant::now()),
            last_target: Some(target),
            pending: None,
        });
        self.wake();
    }

    fn dispatch_scrub_seek(self, target: f64) {
        let ok = self
            .player
            .try_update_value(|p| p.seek(Duration::from_secs_f64(target)).is_ok())
            .unwrap_or(false);
        if ok {
            self.ended.set(false);
            self.position.set(target);
            self.scrub_tracker.update_value(|t| {
                t.in_flight = Some(Instant::now());
                t.last_target = Some(target);
                t.pending = None;
            });
            self.wake();
        }
    }

    fn update_scrub(self, secs: f64) {
        if self.scrubbing.get_untracked().is_none() {
            return;
        }
        let Some(target) = self.clamp_pos(secs) else {
            return;
        };
        self.scrubbing.set(Some(target));
        let now = Instant::now();
        let dispatch_now = self
            .scrub_tracker
            .try_update_value(|t| {
                let busy = t.in_flight.is_some_and(|at| {
                    now.saturating_duration_since(at) < Duration::from_millis(250)
                });
                if busy {
                    t.pending = Some(target);
                    false
                } else {
                    t.last_target
                        .is_none_or(|prev| (target - prev).abs() >= 0.015)
                }
            })
            .unwrap_or(false);
        if dispatch_now {
            self.dispatch_scrub_seek(target);
        }
    }

    fn on_scrub_frame_settled(self) {
        if self.scrubbing.get_untracked().is_none() {
            return;
        }
        let next = self
            .scrub_tracker
            .try_update_value(|t| {
                t.in_flight = None;
                let pending = t.pending.take()?;
                t.last_target
                    .is_none_or(|prev| (pending - prev).abs() >= 0.015)
                    .then_some(pending)
            })
            .flatten();
        if let Some(target) = next {
            self.dispatch_scrub_seek(target);
        }
    }

    fn finish_scrub(self, secs: f64) {
        let Some(prev_target) = self.scrubbing.get_untracked() else {
            return;
        };
        let target = self.clamp_pos(secs).unwrap_or(prev_target);
        let resume = self.scrub_resume.get_untracked();
        let needs_seek = self.scrub_tracker.with_value(|t| {
            t.last_target
                .is_none_or(|pos| (target - pos).abs() >= 0.005)
        });
        let duration = self.meta.get_untracked().duration;
        let at_end = duration.is_some_and(|dur| target >= dur - 0.01);

        self.scrubbing.set(None);
        self.scrub_resume.set(false);
        self.scrub_tracker.set_value(ScrubTracker::default());

        let Some((is_playing, is_ended)) = self.player.try_update_value(|p| {
            if needs_seek || (resume && !at_end && p.ended()) {
                let _ = p.seek(Duration::from_secs_f64(target));
            }
            if resume && !at_end {
                p.play();
            }
            (p.playing(), p.ended())
        }) else {
            return;
        };
        self.playing.set(is_playing);
        self.ended.set(is_ended);
        self.position.set(target);
        self.wake();
    }

    fn cancel_scrub(self) {
        if self.scrubbing.get_untracked().is_none() {
            return;
        }
        let resume = self.scrub_resume.get_untracked();
        self.scrubbing.set(None);
        self.scrub_resume.set(false);
        self.scrub_tracker.set_value(ScrubTracker::default());
        if resume
            && let Some((is_playing, is_ended)) = self.player.try_update_value(|p| {
                p.play();
                (p.playing(), p.ended())
            })
        {
            self.playing.set(is_playing);
            self.ended.set(is_ended);
            self.wake();
        }
    }

    fn set_volume(self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        self.player.with_value(|p| p.set_volume(v));
        self.volume.set(v);
        if v > 0.01 {
            self.last_volume.set(v);
        }
    }

    fn adjust_volume(self, delta: f32) {
        self.set_volume(self.volume.get_untracked() + delta);
    }

    fn toggle_mute(self) {
        if self.volume.get_untracked() > 0.005 {
            self.set_volume(0.0);
        } else {
            let restore = self.last_volume.get_untracked();
            self.set_volume(if restore > 0.01 { restore } else { 1.0 });
        }
    }

    fn set_speed(self, speed: f64) {
        let speed = speed.clamp(0.25, 4.0);
        if let Some(applied) = self.player.try_update_value(|p| {
            p.set_speed(speed);
            p.speed()
        }) {
            self.speed.set(applied);
            self.show_notice(format!("Speed {}", format_speed(applied)));
            self.wake();
        }
    }

    fn step_speed(self, dir: isize) {
        let current = self.speed.get_untracked();
        let idx = SPEEDS
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                (*a - current)
                    .abs()
                    .partial_cmp(&(*b - current).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(3);
        let next = (idx as isize + dir).clamp(0, (SPEEDS.len() - 1) as isize) as usize;
        self.set_speed(SPEEDS[next]);
    }

    fn cycle_speed(self) {
        let current = self.speed.get_untracked();
        let next = SPEEDS
            .iter()
            .copied()
            .find(|&s| s > current + 0.01)
            .unwrap_or(SPEEDS[0]);
        self.set_speed(next);
    }

    fn toggle_loop(self) {
        let on = !self.loop_enabled.get_untracked();
        self.loop_enabled.set(on);
        self.show_notice(if on { "Loop on" } else { "Loop off" });
    }

    fn adjust_sub_delay(self, delta_ms: i64) {
        let next = (self.sub_delay_ms.get_untracked() + delta_ms).clamp(-60_000, 60_000);
        self.set_sub_delay(next);
    }

    fn set_sub_delay(self, delay_ms: i64) {
        let delay_ms = delay_ms.clamp(-60_000, 60_000);
        self.player.try_update_value(|p| {
            p.set_subtitle_delay(videox::SubtitleDelay::from_millis(delay_ms))
        });
        self.sub_delay_ms.set(delay_ms);
        self.show_notice(format!("Subtitle delay {}", format_delay_ms(delay_ms)));
        self.wake();
    }

    fn select_audio(self, id: Option<AudioTrackId>) {
        let mut sel = self.selection.get_untracked();
        if sel.audio == id {
            return;
        }
        sel.audio = id;
        if let Some(updated) = self.player.try_update_value(|p| {
            let _ = p.select(sel);
            p.selection()
        }) {
            self.selection.set(updated);
            self.wake();
        }
    }

    fn select_subtitle(self, id: Option<SubtitleTrackId>) {
        let mut sel = self.selection.get_untracked();
        let had_external = self.external_sub.get_untracked().is_some();
        if sel.subtitle == id && !had_external {
            return;
        }
        sel.subtitle = id;
        if let Some(updated) = self.player.try_update_value(|p| {
            if id.is_none() && had_external {
                p.clear_external_subtitles();
            } else {
                let _ = p.select(sel);
            }
            p.selection()
        }) {
            self.external_sub.set(None);
            self.selection.set(updated);
            self.wake();
        }
    }

    fn toggle_subtitles(self) {
        if self.external_sub.get_untracked().is_some()
            || self.selection.get_untracked().subtitle.is_some()
        {
            self.select_subtitle(None);
            self.show_notice("Subtitles off");
        } else if let Some((id, name)) = self.meta.get_untracked().subtitle_tracks.first().cloned()
        {
            self.select_subtitle(Some(id));
            self.show_notice(format!("Subtitles: {name}"));
        }
    }

    fn load_external_subtitle(self, path: &FsPath) {
        let Some(path_str) = path.to_str().map(ToOwned::to_owned) else {
            return;
        };
        let name = display_name(&path_str);
        let Some(result) = self
            .player
            .try_update_value(|p| p.set_external_subtitles(path))
        else {
            return;
        };
        if let Err(error) = result {
            self.show_notice(format!("Could not load subtitles: {error}"));
            return;
        }
        self.external_sub.set(Some(name.clone()));
        let sel = self.player.with_value(|p| p.selection());
        self.selection.set(sel);
        self.show_notice(format!("Subtitles loaded: {name}"));
        self.wake();
    }

    fn open_source(self, source: &str, window: &WindowHandle) {
        let device = self.device.get_value();
        let wake = self.wake_cb.get_value();
        let volume = self.volume.get_untracked();
        let speed = self.speed.get_untracked();
        let size = self.output_size.get_value();
        let mut next_player = match Player::builder(source)
            .device(device)
            .wake(move || wake())
            .open()
        {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("Could not open {}: {e:#}", display_name(source));
                eprintln!("{msg}");
                self.show_notice(msg);
                return;
            }
        };
        next_player.set_volume(volume);
        next_player.set_speed(speed);
        if let Some(dims) = size {
            let _ = next_player.set_output_size(Some(dims));
        }
        next_player.play();

        let next_meta = MediaMeta::from_player(&next_player);
        let next_sel = next_player.selection();
        let next_q = next_player.quality();
        let name = display_name(source);

        self.preview.reset(Some(source));
        self.player.set_value(next_player);
        self.meta.set(next_meta);
        self.source_name.set(name.clone());
        self.selection.set(next_sel);
        self.quality.set(next_q);
        self.external_sub.set(None);
        self.sub_delay_ms.set(0);
        self.scrubbing.set(None);
        self.scrub_resume.set(false);
        self.scrub_tracker.set_value(ScrubTracker::default());
        self.ended.set(false);
        self.playing.set(true);
        self.position.set(0.0);
        self.path.set(None);
        self.dropped.set(0);
        self.menu_open.set(false);
        window.set_title(format!("{name} • zgui"));
        self.show_notice(format!("Opened {name}"));
        self.wake();
    }

    fn handle_drop(self, paths: &[std::path::PathBuf], window: &WindowHandle) {
        let Some(first) = paths.first() else {
            return;
        };
        let is_sub = first
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "ass" | "ssa" | "srt" | "vtt" | "sub" | "sup"
                )
            });
        if is_sub {
            self.load_external_subtitle(first);
        } else if let Some(path_str) = first.to_str() {
            self.open_source(path_str, window);
        }
    }

    fn jump_chapter(self, index: usize) {
        let chapters = self.meta.get_untracked().chapters;
        let Some((_, start_us, title, _)) = chapters.get(index).cloned() else {
            return;
        };
        let ok = self
            .player
            .try_update_value(|p| p.chapter(index).is_ok())
            .unwrap_or(false);
        if ok {
            self.ended.set(false);
            self.position.set(start_us.max(0) as f64 / 1e6);
            self.menu_open.set(false);
            self.show_notice(title);
            self.wake();
        }
    }

    fn step_chapter(self, dir: isize) {
        let chapters = self.meta.get_untracked().chapters;
        if chapters.is_empty() {
            return;
        }
        let pos_us = (self.position.get_untracked() * 1e6) as i64;
        let current = chapters
            .iter()
            .rposition(|(_, start, _, _)| *start <= pos_us)
            .unwrap_or(0);
        let target = if dir < 0 {
            let cur_start = chapters[current].1;
            if pos_us - cur_start > 1_500_000 || current == 0 {
                current
            } else {
                current - 1
            }
        } else {
            (current + 1).min(chapters.len() - 1)
        };
        self.jump_chapter(target);
    }

    fn set_quality(self, q: Quality) {
        if self.quality.get_untracked() == q {
            return;
        }
        if let Some((updated_q, updated_sel)) = self.player.try_update_value(|p| {
            let _ = p.set_quality(q);
            (p.quality(), p.selection())
        }) {
            self.quality.set(updated_q);
            self.selection.set(updated_sel);
            self.wake();
        }
    }

    fn sync_from_player(self, p: &Player, frame_prepared: bool) {
        self.clear_expired_notice();
        let is_playing = p.playing();
        if self.playing.get_untracked() != is_playing {
            self.playing.set(is_playing);
        }
        let is_ended = p.ended();
        if self.ended.get_untracked() != is_ended {
            self.ended.set(is_ended);
        }
        let duration = self.meta.get_untracked().duration;
        let raw_pos = if is_ended {
            duration.unwrap_or_else(|| p.position().as_secs_f64())
        } else {
            p.position().as_secs_f64()
        };
        // Avoid dirtying the timeline CSS variable on in-between refreshes where
        // no new video frame was presented; unnecessary UI commits consume a
        // display refresh slot and trigger compose-ahead holds on pointer/key presses.
        let pos_delta = (self.position.get_untracked() - raw_pos).abs();
        if frame_prepared || is_ended || !is_playing && pos_delta >= 0.005 || pos_delta >= 0.05 {
            self.position.set(raw_pos);
        }
        let stats = p.stats();
        if self.path.get_untracked() != stats.path {
            self.path.set(stats.path);
        }
        if self.dropped.get_untracked() != stats.dropped {
            self.dropped.set(stats.dropped);
        }
        if self.stats_open.get_untracked() {
            let now = Instant::now();
            if now.saturating_duration_since(self.last_stats_at.get_value())
                >= Duration::from_millis(200)
            {
                self.stats_snapshot.set(stats.clone());
                self.last_stats_at.set_value(now);
            }
        }
        let sel = p.selection();
        if self.selection.get_untracked() != sel {
            self.selection.set(sel);
        }
        let q = p.quality();
        if self.quality.get_untracked() != q {
            self.quality.set(q);
        }
    }
}

fn display_name(source: &str) -> String {
    FsPath::new(source)
        .file_name()
        .and_then(|s| s.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| source.to_owned())
}

fn format_time(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn format_speed(speed: f64) -> String {
    if (speed - speed.round()).abs() < 0.01 {
        format!("{}×", speed.round() as i32)
    } else if ((speed * 10.0) - (speed * 10.0).round()).abs() < 0.01 {
        format!("{speed:.1}×")
    } else {
        format!("{speed:.2}×")
    }
}

fn format_delay_ms(ms: i64) -> String {
    let secs = ms as f64 / 1000.0;
    if ms > 0 {
        format!("+{secs:.1}s")
    } else {
        format!("{secs:.1}s")
    }
}

fn track_label(track: &Track, fallback_index: usize) -> String {
    let title = track.title.trim();
    let lang = track.language.trim();
    let codec = track.codec.trim();
    let mut parts = Vec::new();
    if !title.is_empty() {
        parts.push(title.to_string());
    }
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("und") {
        parts.push(lang.to_string());
    }
    if !codec.is_empty() {
        let fmt_codec = codec.to_uppercase();
        if parts.is_empty() {
            parts.push(fmt_codec);
        } else {
            parts.push(format!("({fmt_codec})"));
        }
    }
    if parts.is_empty() {
        format!("Track {}", fallback_index + 1)
    } else {
        parts.join(" ")
    }
}

fn format_bitrate(bps: u64) -> String {
    if bps >= 1_000_000 {
        format!("{:.1} Mbps", bps as f64 / 1_000_000.0)
    } else {
        format!("{} kbps", (bps / 1000).max(1))
    }
}

fn path_label(path: Option<DecodePath>) -> &'static str {
    match path {
        Some(DecodePath::Hardware) => "Hardware",
        Some(DecodePath::SoftwareGpu) => "Software GPU",
        Some(DecodePath::HardwareDownload) => "HW Download",
        Some(DecodePath::Software) => "Software",
        Some(_) => "Unknown",
        None => "Starting",
    }
}

fn slider_fraction(node: NodeRef, x_css: f32) -> Option<f64> {
    let bounds = node.window_bounds()?;
    if bounds.size.width.0 <= 0.0 {
        return None;
    }
    let x = x_css * node.scale();
    Some(f64::from((x - bounds.origin.x.0) / bounds.size.width.0).clamp(0.0, 1.0))
}

fn toggle_fullscreen(window: &WindowHandle) {
    let next = if window.fullscreen().get_untracked().is_some() {
        None
    } else {
        Some(FullscreenMode::Borderless)
    };
    window.set_fullscreen(next);
}

// One timer per host. A new deadline replaces its predecessor. All GPU work
// and player polling stay on the UI thread, including during window resizes.
fn video(
    mut output: Output,
    display: Arc<Mutex<Display>>,
    source: &str,
) -> anyhow::Result<(SurfaceHandle, Controller)> {
    let windows = use_windows();
    let handle = SurfaceHandle::new(Default::default());
    let tick = RwSignal::new(0u64);
    let ui = ui();
    let lifetime = Arc::new(());
    let active = Arc::downgrade(&lifetime);
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let active = active.clone();
        ui.post(move || {
            if active.upgrade().is_some() {
                tick.update(|n| *n += 1);
            }
        });
    });
    let (schedule, timer) = mpsc::channel::<Option<Instant>>();
    let notify = wake.clone();
    std::thread::spawn(move || {
        let mut next = None::<Instant>;
        loop {
            let msg = match next {
                None => timer
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                Some(at) => timer.recv_timeout(at.saturating_duration_since(Instant::now())),
            };
            match msg {
                Ok(at) => next = at,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    next = None;
                    notify();
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    let (tx, rx) = mpsc::channel();
    let events_wake = wake.clone();
    handle.set_events(move |event| {
        let _ = tx.send(event);
        events_wake();
    });
    let device = output.native();
    let player_wake = wake.clone();
    let player = Player::builder(source)
        .device(device.clone())
        .wake(move || player_wake())
        .open()?;
    if std::env::var_os("VIDEO_MUTE").is_some() {
        player.set_volume(0.0);
    }
    let meta = RwSignal::new(MediaMeta::from_player(&player));
    let initial_vol = player.volume();
    let initial_sel = player.selection();
    let initial_quality = player.quality();
    let initial_stats = player.stats().clone();
    let player_store = StoredValue::new_local(player);
    let output_size = StoredValue::new_local(None::<(u32, u32)>);
    let ctrl = Controller {
        preview: Preview::new(source, wake.clone()),
        player: player_store,
        device: StoredValue::new_local(device),
        wake_cb: StoredValue::new_local(wake),
        output_size,
        meta,
        source_name: RwSignal::new(display_name(source)),
        tick,
        playing: RwSignal::new(false),
        ended: RwSignal::new(false),
        position: RwSignal::new(0.0),
        scrubbing: RwSignal::new(None),
        scrub_resume: RwSignal::new(false),
        scrub_tracker: StoredValue::new_local(ScrubTracker::default()),
        volume: RwSignal::new(initial_vol),
        last_volume: RwSignal::new(if initial_vol > 0.01 { initial_vol } else { 1.0 }),
        speed: RwSignal::new(1.0),
        loop_enabled: RwSignal::new(false),
        sub_delay_ms: RwSignal::new(0),
        external_sub: RwSignal::new(None),
        selection: RwSignal::new(initial_sel),
        quality: RwSignal::new(initial_quality),
        path: RwSignal::new(None),
        dropped: RwSignal::new(0),
        stats_open: RwSignal::new(false),
        stats_snapshot: RwSignal::new(initial_stats),
        last_stats_at: StoredValue::new_local(Instant::now()),
        menu_open: RwSignal::new(false),
        notice: RwSignal::new(None),
    };

    let timers = Timers::current();
    let mut attached = false;
    let mut quitting = false;
    let drop_log = std::env::var_os("VIDEO_DROP_LOG").is_some();
    let mut last_tick_at = Instant::now();
    let mut last_dropped = 0u64;
    let sink = handle.clone();
    let effect = RenderEffect::new(move |previous: Option<Option<_>>| {
        drop(previous);
        tick.get();
        let tick_now = Instant::now();
        let dt_ms = tick_now
            .saturating_duration_since(last_tick_at)
            .as_secs_f64()
            * 1000.0;
        last_tick_at = tick_now;
        let mut quit = false;
        let mut scrub_settled = false;
        let mut keep_polling = false;
        let deadline = player_store.try_update_value(|p| {
            for event in rx.try_iter() {
                match event {
                    SurfaceEvent::Attached { size, .. } | SurfaceEvent::Resized { size, .. } => {
                        output_size.set_value(Some((size.width, size.height)));
                        let _ = p.set_output_size(Some((size.width, size.height)));
                        if !attached {
                            attached = true;
                            p.play();
                        }
                    }
                    SurfaceEvent::DeviceLost { gpu } => {
                        output = Output::attach(gpu.device(), gpu.queue());
                        ctrl.device.set_value(None);
                        p.set_output(None, false);
                        ctrl.preview.reset(None);
                    }
                    SurfaceEvent::Detached => {
                        ctrl.preview.hide();
                        attached = false;
                        p.pause();
                    }
                    SurfaceEvent::Visible(visible) => {
                        if !visible {
                            ctrl.preview.hide();
                        }
                        if visible && attached && ctrl.scrubbing.get_untracked().is_none() {
                            p.play();
                        } else {
                            p.pause();
                        }
                    }
                }
            }
            if !attached {
                return None;
            }
            let timing = display.lock().unwrap().timing(p);
            let mut frame_prepared = false;
            if let Some((id, frame)) = p.prepare_frame(timing) {
                frame_prepared = true;
                scrub_settled = true;
                let st = p.stats();
                if drop_log && st.dropped > last_dropped {
                    eprintln!(
                        "DROP +{} (total={} skipped={}) dt={dt_ms:.1}ms speed={} pts={:.3}s pos={:.3}s audio_clk={} refresh={:.2}ms skew={:?}us pred_err={:?}us",
                        st.dropped - last_dropped,
                        st.dropped,
                        st.skipped_before_render,
                        p.speed(),
                        frame.pts as f64 / 1e6,
                        p.position().as_secs_f64(),
                        st.audio_clock,
                        timing.refresh.as_secs_f64() * 1000.0,
                        st.media_skew_us,
                        st.prediction_error_us
                    );
                    last_dropped = st.dropped;
                }
                match output.texture(frame) {
                    Ok(t) => {
                        display.lock().unwrap().offered = Some(id);
                        sink.present(Arc::new(t));
                    }
                    Err(e) => eprintln!("{e:#}"),
                }
            }
            while let Some(e) = p.event() {
                if let Event::QualityChanged(_) = e {
                    ctrl.selection.set(p.selection());
                }
                if matches!(e, Event::Ended | Event::Error(_)) {
                    scrub_settled = true;
                }
                eprintln!("{e:?}");
            }
            if p.ended() {
                if std::env::var_os("VIDEO_EXIT").is_some() {
                    if !quitting {
                        eprintln!("{:?}", p.stats());
                        quitting = true;
                        quit = true;
                    }
                } else if ctrl.loop_enabled.get_untracked()
                    && ctrl.scrubbing.get_untracked().is_none()
                    && p.info().seekable
                {
                    p.play();
                }
            }
            ctrl.preview.poll(p, &output);
            ctrl.sync_from_player(p, frame_prepared);
            keep_polling = p.playing() && !quitting;
            Some(p.next_deadline(timing))
        });
        if quit {
            let _ = schedule.send(None);
            windows.quit();
            None
        } else {
            let next_frame = if keep_polling {
                if let Some(timers) = &timers {
                    // Poll on every rendered frame while playing so UI events
                    // (clicks, key presses, transitions, popovers) never commit
                    // a refresh slot without checking whether a video frame is due.
                    Some(timers.request_frame(move |_| {
                        tick.update(|n| *n += 1);
                    }))
                } else {
                    if let Some(Some(deadline)) = deadline {
                        let _ = schedule.send(deadline);
                    }
                    None
                }
            } else {
                let _ = schedule.send(None);
                None
            };
            if scrub_settled {
                ctrl.on_scrub_frame_settled();
            }
            next_frame
        }
    });
    on_cleanup_local(move || {
        drop(lifetime);
        drop(effect);
    });
    Ok((handle, ctrl))
}

#[component]
fn PlayerView(handle: SurfaceHandle, ctrl: Controller) -> impl IntoView {
    let window = StoredValue::new_local(use_window());
    let anchor = NodeRef::new();
    let stage_ref = NodeRef::new();
    let timeline_ref = NodeRef::new();
    let volume_ref = NodeRef::new();
    let popover_ref = NodeRef::new();
    let tracks_btn_ref = NodeRef::new();

    // Window-wide keyboard shortcuts work immediately before any control is focused.
    let shortcut_guard = RenderEffect::new(move |previous: Option<Option<WindowShortcut>>| {
        drop(previous);
        anchor.get();
        anchor.window_shortcut()
    });
    on_cleanup_local(move || drop(shortcut_guard));

    // Dismiss the tracks popover on any pointer press outside it and its trigger.
    let menu_open = ctrl.menu_open;
    let dismissed_on_stage = RwSignal::new_local(false);
    let dismiss_guard = RenderEffect::new(move |previous: Option<Option<ListenerGuard>>| {
        drop(previous);
        if !menu_open.get() {
            return None;
        }
        let root = anchor.window_root()?;
        root.listen(events::POINTER_DOWN, ListenerOptions::CAPTURE, move |ev| {
            if !popover_ref.contains(ev.target) && !tracks_btn_ref.contains(ev.target) {
                if stage_ref.contains(ev.target) {
                    dismissed_on_stage.set(true);
                }
                menu_open.set(false);
            }
        })
    });
    on_cleanup_local(move || drop(dismiss_guard));

    // Keep the video surface fitted to the stage box at the source's true display aspect ratio.
    let stage_size = stage_ref.observe_content_size();
    let fitted_video_size = Memo::new(move |_| {
        let size = stage_size.get();
        let aspect = ctrl.meta.get().aspect;
        let scale = stage_ref.scale().max(1.0);
        let sw = size.width.0 / scale;
        let sh = size.height.0 / scale;
        if sw <= 1.0 || sh <= 1.0 {
            return None;
        }
        let w = sw.min(sh * aspect);
        let h = w / aspect;
        Some((w, h))
    });

    let displayed_pos = move || ctrl.scrubbing.get().unwrap_or_else(|| ctrl.position.get());
    let elapsed_text = Memo::new(move |_| format_time(displayed_pos()));
    let total_text = Memo::new(move |_| ctrl.meta.get().duration.map(format_time));
    let seek_pct = move || {
        let Some(dur) = ctrl.meta.get().duration else {
            return Some("0%".to_string());
        };
        let frac = (displayed_pos() / dur).clamp(0.0, 1.0);
        Some(format!("{:.4}%", frac * 100.0))
    };
    let volume_pct = move || Some(format!("{:.2}%", ctrl.volume.get() * 100.0));
    let volume_dragging = RwSignal::new_local(false);
    let hover_timeline = ctrl.preview.hover;

    let chapter_markers = Memo::new(move |_| {
        let meta = ctrl.meta.get();
        let Some(dur) = meta.duration else {
            return Vec::new();
        };
        meta.chapters
            .iter()
            .filter_map(|(i, start, _, _)| {
                let s = *start as f64 / 1e6;
                (s > 0.05 && s < dur - 0.05).then_some((*i, (s / dur) * 100.0))
            })
            .collect::<Vec<_>>()
    });

    let active_chapter = Memo::new(move |_| {
        let pos_us = (displayed_pos() * 1e6) as i64;
        ctrl.meta
            .get()
            .chapters
            .iter()
            .rev()
            .find(|(_, start, _, _)| *start <= pos_us)
            .map(|(i, _, _, _)| *i)
    });

    let hover_label = Memo::new(move |_| {
        let (_, secs) = hover_timeline.get()?;
        let time = format_time(secs);
        let pos_us = (secs * 1e6) as i64;
        let chapter = ctrl.meta.with(|meta| {
            meta.chapters
                .iter()
                .rev()
                .find(|(_, start, _, _)| *start <= pos_us)
                .map(|(_, _, title, _)| title.clone())
        });
        Some(match chapter {
            Some(title) => format!("{time}  {title}"),
            None => time,
        })
    });

    let hover_at = move |x| {
        let duration = ctrl
            .meta
            .with_untracked(|m| m.duration.filter(|_| m.seekable))?;
        let fraction = slider_fraction(timeline_ref, x)?;
        let seconds = fraction * duration;
        ctrl.preview.show(fraction, seconds);
        Some(seconds)
    };

    let rail_size = timeline_ref.observe_content_size();
    let hover_x = move || {
        let (frac, _) = hover_timeline.get()?;
        let width = rail_size.get().width.0 / timeline_ref.scale().max(1.0);
        // The rail is inset by 14px and the tooltip is at most 210px wide.
        let margin = 105.0_f32.min(width / 2.0);
        let x = 14.0 + (frac as f32 * width).clamp(margin, width - margin);
        Some(format!("{x:.2}px"))
    };
    let preview_size = Memo::new(move |_| {
        let (width, height) = ctrl.preview.size.get()?;
        let scale = stage_ref.scale().max(1.0);
        let stage = stage_size.get();
        let max_w = (stage.width.0 / scale - 42.0).clamp(1.0, 196.0);
        let max_h = (stage.height.0 / scale - 44.0).clamp(1.0, 110.0);
        let factor = (max_w / width as f32).min(max_h / height as f32);
        Some((width as f32 * factor, height as f32 * factor))
    });

    view! {
        column(
            class = "player",
            node_ref = anchor,
            on:drop = move |ev| {
                window.with_value(|w| ctrl.handle_drop(&ev.paths, w));
            },
            on:key_down:capture = move |ev| {
                if ev.modifiers.control() || ev.modifiers.alt() || ev.modifiers.meta() {
                    return;
                }
                let seek_step = ctrl
                    .meta
                    .get_untracked()
                    .duration
                    .map(|d| if d <= 30.0 { 2.0 } else { 5.0 })
                    .unwrap_or(5.0);
                let handled = match &ev.key {
                    Key::Named(NamedKey::Space) => {
                        ctrl.toggle_play();
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("k") => {
                        ctrl.toggle_play();
                        true
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        ctrl.seek_by(-seek_step);
                        true
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        ctrl.seek_by(seek_step);
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("j") => {
                        ctrl.seek_by(-seek_step);
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("l") => {
                        ctrl.seek_by(seek_step);
                        true
                    }
                    Key::Character(k) if k == "." => {
                        ctrl.step_forward();
                        true
                    }
                    Key::Character(k) if k == "," => {
                        ctrl.step_backward();
                        true
                    }
                    Key::Character(k) if k == "[" => {
                        ctrl.step_speed(-1);
                        true
                    }
                    Key::Character(k) if k == "]" => {
                        ctrl.step_speed(1);
                        true
                    }
                    Key::Named(NamedKey::Backspace) => {
                        ctrl.set_speed(1.0);
                        true
                    }
                    Key::Named(NamedKey::Home) => {
                        ctrl.seek_to(0.0);
                        true
                    }
                    Key::Named(NamedKey::End) => {
                        if let Some(dur) = ctrl.meta.get_untracked().duration {
                            ctrl.seek_to((dur - 0.5).max(0.0));
                        }
                        true
                    }
                    Key::Named(NamedKey::PageUp) => {
                        ctrl.step_chapter(-1);
                        true
                    }
                    Key::Named(NamedKey::PageDown) => {
                        ctrl.step_chapter(1);
                        true
                    }
                    Key::Named(NamedKey::ArrowUp) => {
                        ctrl.adjust_volume(0.1);
                        true
                    }
                    Key::Named(NamedKey::ArrowDown) => {
                        ctrl.adjust_volume(-0.1);
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("m") => {
                        ctrl.toggle_mute();
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("r") => {
                        ctrl.toggle_loop();
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("f") => {
                        window.with_value(toggle_fullscreen);
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("c") => {
                        ctrl.toggle_subtitles();
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("z") => {
                        ctrl.adjust_sub_delay(-100);
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("x") => {
                        ctrl.adjust_sub_delay(100);
                        true
                    }
                    Key::Character(k) if k.eq_ignore_ascii_case("i") => {
                        let next = !ctrl.stats_open.get_untracked();
                        ctrl.stats_open.set(next);
                        if next {
                            ctrl.player
                                .with_value(|p| ctrl.stats_snapshot.set(p.stats().clone()));
                        }
                        true
                    }
                    Key::Character(k) if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => {
                        let digit = (k.as_bytes()[0] - b'0') as f64;
                        ctrl.seek_fraction(digit / 10.0);
                        true
                    }
                    Key::Named(NamedKey::Escape) => {
                        if ctrl.menu_open.get_untracked() {
                            ctrl.menu_open.set(false);
                            true
                        } else if ctrl.stats_open.get_untracked() {
                            ctrl.stats_open.set(false);
                            true
                        } else if window.with_value(|w| w.fullscreen().get_untracked().is_some()) {
                            window.with_value(|w| w.set_fullscreen(None));
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if handled {
                    ev.prevent_default();
                    ev.stop_propagation();
                }
            }
        ) {
            box(
                class = "stage",
                node_ref = stage_ref,
                on:click = move |_| {
                    if dismissed_on_stage.get_untracked() {
                        dismissed_on_stage.set(false);
                    } else if ctrl.menu_open.get_untracked() {
                        ctrl.menu_open.set(false);
                    } else {
                        ctrl.toggle_play();
                    }
                },
                on:double_click = move |_| window.with_value(toggle_fullscreen)
            ) {
                {zgui::elements::surface()
                    .class("video")
                    .style_property("width", move || {
                        fitted_video_size.get().map(|(w, _)| format!("{w:.2}px"))
                    })
                    .style_property("height", move || {
                        fitted_video_size.get().map(|(_, h)| format!("{h:.2}px"))
                    })
                    .source(&handle)
                    .into_view()}
            }

            if move || ctrl.stats_open.get() {
                column(class = "hud") {
                    text(class = "hud__title") {{move || ctrl.source_name.get()}}
                    row(class = "hud__row") {
                        text(class = "hud__key") {"Stream"}
                        text(class = "hud__val") {
                            {move || {
                                let m = ctrl.meta.get();
                                let mut s = format!(
                                    "{} {}×{}",
                                    m.video_codec.to_uppercase(),
                                    m.video_width,
                                    m.video_height
                                );
                                if m.video_depth > 0 {
                                    s.push_str(&format!(" {}-bit", m.video_depth));
                                }
                                if m.sar_num != m.sar_den && m.sar_num > 0 && m.sar_den > 0 {
                                    s.push_str(&format!(" SAR {}:{}", m.sar_num, m.sar_den));
                                }
                                if m.rotation != 0 {
                                    s.push_str(&format!(" {}°", m.rotation));
                                }
                                s
                            }}
                        }
                    }
                    row(class = "hud__row") {
                        text(class = "hud__key") {"Container"}
                        text(class = "hud__val") {{move || ctrl.meta.get().format}}
                    }
                    row(class = "hud__row") {
                        text(class = "hud__key") {"Pipeline"}
                        text(class = "hud__val") {
                            {move || {
                                let st = ctrl.stats_snapshot.get();
                                match st.decoder {
                                    Some(dec) => format!("{} ({dec:?})", path_label(st.path)),
                                    None => path_label(st.path).to_string(),
                                }
                            }}
                        }
                    }
                    row(class = "hud__row") {
                        text(class = "hud__key") {"Frames"}
                        text(class = "hud__val") {
                            {move || {
                                let st = ctrl.stats_snapshot.get();
                                format!(
                                    "{} shown, {} dropped ({} skipped)",
                                    st.frames, st.dropped, st.skipped_before_render
                                )
                            }}
                        }
                    }
                    row(class = "hud__row") {
                        text(class = "hud__key") {"GPU pass"}
                        text(class = "hud__val") {
                            {move || {
                                let st = ctrl.stats_snapshot.get();
                                let avg = if st.frames > 0 {
                                    st.gpu_pass_ns as f64 / st.frames as f64 / 1e6
                                } else {
                                    0.0
                                };
                                format!(
                                    "{avg:.2} ms avg, {} up / {} down",
                                    st.upload_bytes, st.download_bytes
                                )
                            }}
                        }
                    }
                    row(class = "hud__row") {
                        text(class = "hud__key") {"Clock"}
                        text(class = "hud__val") {
                            {move || {
                                let st = ctrl.stats_snapshot.get();
                                let src = if st.audio_clock { "Audio" } else { "Monotonic" };
                                let skew = st
                                    .media_skew_us
                                    .map(|us| format!(", skew {:.1} ms", us as f64 / 1000.0))
                                    .unwrap_or_default();
                                format!("{src} {}{skew}", format_speed(ctrl.speed.get()))
                            }}
                        }
                    }
                }
            }

            if move || ctrl.notice.get().is_some() {
                box(class = "notice") {
                    text(class = "notice__text") {
                        {move || ctrl.notice.get().map(|(_, m)| m).unwrap_or_default()}
                    }
                }
            }

            column(class = "deck") {
                control(
                    class = "timeline",
                    class:timeline-disabled = move || {
                        let m = ctrl.meta.get();
                        !(m.seekable && m.duration.is_some())
                    },
                    class:timeline-scrubbing = move || ctrl.scrubbing.get().is_some(),
                    var:--seek = seek_pct,
                    var:--hover-x = hover_x,
                    tabindex = {Focus::Sequential},
                    a11y:role = Role::Slider,
                    a11y:label = "Playback position",
                    on:pointer_down = move |ev| {
                        if ev.button == Some(PointerButton::Primary)
                            && let Some(seconds) = hover_at(ev.position.x.0)
                        {
                            ev.capture_pointer();
                            ctrl.begin_scrub(seconds);
                        }
                    },
                    on:pointer_move = move |ev| {
                        if let Some(seconds) = hover_at(ev.position.x.0)
                            && ctrl.scrubbing.get_untracked().is_some()
                        {
                            ctrl.update_scrub(seconds);
                        }
                    },
                    on:pointer_leave = move |_| {
                        if ctrl.scrubbing.get_untracked().is_none() {
                            ctrl.preview.hide();
                        }
                    },
                    on:pointer_up = move |ev| {
                        if let Some(target) = ctrl.scrubbing.get_untracked() {
                            ev.release_pointer();
                            let final_pos = hover_at(ev.position.x.0).unwrap_or(target);
                            ctrl.finish_scrub(final_pos);
                            let scale = timeline_ref.scale();
                            let x = ev.position.x.0 * scale;
                            let y = ev.position.y.0 * scale;
                            let inside = ev.bounds().is_some_and(|b| {
                                (b.origin.x.0..b.origin.x.0 + b.size.width.0).contains(&x)
                                    && (b.origin.y.0..b.origin.y.0 + b.size.height.0).contains(&y)
                            });
                            if !(**ev).kind.can_hover() || !inside {
                                ctrl.preview.hide();
                            }
                        }
                    },
                    on:pointer_cancel = move |ev| {
                        ctrl.preview.hide();
                        if ctrl.scrubbing.get_untracked().is_some() {
                            ev.release_pointer();
                            ctrl.cancel_scrub();
                        }
                    }
                ) {
                    if move || hover_label.get().is_some() {
                        column(class = "timeline__tooltip") {
                            if move || preview_size.get().is_some() {
                                {zgui::elements::surface()
                                    .class("timeline__preview")
                                    .style_property("width", move || {
                                        preview_size.get().map(|(w, _)| format!("{w:.2}px"))
                                    })
                                    .style_property("height", move || {
                                        preview_size.get().map(|(_, h)| format!("{h:.2}px"))
                                    })
                                    .source(&ctrl.preview.surface.get_value())
                                    .into_view()}
                            }
                            text(class = "timeline__tooltip-text") {
                                {move || hover_label.get().unwrap_or_default()}
                            }
                        }
                    }
                    box(class = "timeline__rail") {
                        box(class = "timeline__track", node_ref = timeline_ref) {
                            box(class = "timeline__fill")
                            for chapter in move || chapter_markers.get(), key = |c: &(usize, f64)| c.0 {
                                box(
                                    class = "timeline__chapter",
                                    style:left = format!("{:.4}%", chapter.1)
                                )
                            }
                        }
                        box(class = "timeline__thumb")
                    }
                }

                row(class = "controls") {
                    control(
                        class = "icon-btn icon-btn--play",
                        tabindex = Focus::Sequential,
                        a11y:role = Role::Button,
                        a11y:label = "Play or pause",
                        on:click = move |_| ctrl.toggle_play()
                    ) {
                        if move || {
                            ctrl.playing.get()
                                || (ctrl.scrubbing.get().is_some() && ctrl.scrub_resume.get())
                        } {
                            vector(class = "icon icon--play", prop:svg = ICON_PAUSE)
                        } else {
                            if move || ctrl.ended.get() && ctrl.meta.get().seekable {
                                vector(class = "icon icon--play", prop:svg = ICON_REPLAY)
                            } else {
                                vector(class = "icon icon--play", prop:svg = ICON_PLAY)
                            }
                        }
                    }

                    if move || ctrl.meta.get().chapters.len() > 1 {
                        row(class = "chapter-nav") {
                            control(
                                class = "icon-btn icon-btn--sm",
                                tabindex = Focus::Sequential,
                                a11y:role = Role::Button,
                                a11y:label = "Previous chapter",
                                on:click = move |_| ctrl.step_chapter(-1)
                            ) {
                                vector(class = "icon icon--sm", prop:svg = ICON_PREV)
                            }
                            control(
                                class = "icon-btn icon-btn--sm",
                                tabindex = Focus::Sequential,
                                a11y:role = Role::Button,
                                a11y:label = "Next chapter",
                                on:click = move |_| ctrl.step_chapter(1)
                            ) {
                                vector(class = "icon icon--sm", prop:svg = ICON_NEXT)
                            }
                        }
                    }

                    row(class = "timecode") {
                        if move || total_text.get().is_some() {
                            row(class = "timecode__pair") {
                                text(class = "timecode__current") {{move || elapsed_text.get()}}
                                text(class = "timecode__sep") {"/"}
                                text(class = "timecode__total") {
                                    {move || total_text.get().unwrap_or_default()}
                                }
                            }
                        } else {
                            row(class = "timecode__live") {
                                box(class = "live-dot")
                                text(class = "timecode__current") {"Live"}
                                text(class = "timecode__total") {{move || elapsed_text.get()}}
                            }
                        }
                    }

                    spacer()

                    row(
                        class = "volume",
                        on:wheel = move |ev| {
                            let dy = match ev.delta {
                                ScrollDelta::Lines { y, .. } => y,
                                ScrollDelta::Pixels(sz) => sz.height.0 / 40.0,
                                _ => 0.0,
                            };
                            if dy.abs() > 0.01 {
                                ctrl.adjust_volume(if dy < 0.0 { 0.05 } else { -0.05 });
                                ev.prevent_default();
                            }
                        }
                    ) {
                        control(
                            class = "icon-btn",
                            tabindex = Focus::Sequential,
                            a11y:role = Role::Button,
                            a11y:label = "Mute or unmute",
                            on:click = move |_| ctrl.toggle_mute()
                        ) {
                            if move || ctrl.volume.get() <= 0.005 {
                                vector(class = "icon", prop:svg = ICON_VOL_MUTE)
                            } else {
                                if move || ctrl.volume.get() < 0.5 {
                                    vector(class = "icon", prop:svg = ICON_VOL_LOW)
                                } else {
                                    vector(class = "icon", prop:svg = ICON_VOL_HIGH)
                                }
                            }
                        }

                        control(
                            class = "volume__slider",
                            class:volume-dragging = move || volume_dragging.get(),
                            var:--vol = volume_pct,
                            tabindex = Focus::Sequential,
                            a11y:role = Role::Slider,
                            a11y:label = "Volume",
                            on:pointer_down = move |ev| {
                                if ev.button != Some(PointerButton::Primary) {
                                    return;
                                }
                                if let Some(frac) = slider_fraction(volume_ref, ev.position.x.0) {
                                    ev.capture_pointer();
                                    volume_dragging.set(true);
                                    ctrl.set_volume(frac as f32);
                                }
                            },
                            on:pointer_move = move |ev| {
                                if !volume_dragging.get_untracked() {
                                    return;
                                }
                                if let Some(frac) = slider_fraction(volume_ref, ev.position.x.0) {
                                    ctrl.set_volume(frac as f32);
                                }
                            },
                            on:pointer_up = move |ev| {
                                if volume_dragging.get_untracked() {
                                    volume_dragging.set(false);
                                    ev.release_pointer();
                                }
                            },
                            on:pointer_cancel = move |ev| {
                                if volume_dragging.get_untracked() {
                                    volume_dragging.set(false);
                                    ev.release_pointer();
                                }
                            }
                        ) {
                            box(class = "volume__rail") {
                                box(class = "volume__track", node_ref = volume_ref) {
                                    box(class = "volume__fill")
                                }
                                box(class = "volume__thumb")
                            }
                        }
                    }

                    control(
                        class = "icon-btn",
                        class:icon-active = move || ctrl.loop_enabled.get(),
                        tabindex = Focus::Sequential,
                        a11y:role = Role::Button,
                        a11y:label = "Toggle loop",
                        on:click = move |_| ctrl.toggle_loop()
                    ) {
                        vector(class = "icon icon--sm", prop:svg = ICON_LOOP)
                    }

                    control(
                        class = "speed-btn",
                        class:speed-active = move || (ctrl.speed.get() - 1.0).abs() > 0.01,
                        tabindex = Focus::Sequential,
                        a11y:role = Role::Button,
                        a11y:label = "Playback speed",
                        on:click = move |_| ctrl.cycle_speed()
                    ) {
                        text(class = "speed-btn__label") {{move || format_speed(ctrl.speed.get())}}
                    }

                    control(
                        class = "tracks-btn",
                        class:tracks-open = move || ctrl.menu_open.get(),
                        node_ref = tracks_btn_ref,
                        tabindex = Focus::Sequential,
                        a11y:role = Role::Button,
                        a11y:label = "Tracks and playback options",
                        on:click = move |_| ctrl.menu_open.update(|open| *open = !*open)
                    ) {
                        vector(class = "icon icon--sm", prop:svg = ICON_TRACKS)
                        text(class = "tracks-btn__label") {"Tracks"}
                        vector(
                            class = "icon icon--xs tracks-btn__chevron",
                            prop:svg = ICON_CHEVRON
                        )
                    }

                    control(
                        class = "telemetry",
                        class:telemetry-open = move || ctrl.stats_open.get(),
                        tabindex = Focus::Sequential,
                        a11y:role = Role::Button,
                        a11y:label = "Toggle media stats",
                        on:click = move |_| {
                            let next = !ctrl.stats_open.get_untracked();
                            ctrl.stats_open.set(next);
                            if next {
                                ctrl.player
                                    .with_value(|p| ctrl.stats_snapshot.set(p.stats().clone()));
                            }
                        }
                    ) {
                        box(
                            class = "telemetry__dot",
                            class:dot-hw = move || ctrl.path.get() == Some(DecodePath::Hardware),
                            class:dot-warn = move || {
                                matches!(
                                    ctrl.path.get(),
                                    Some(DecodePath::Software | DecodePath::HardwareDownload | DecodePath::SoftwareGpu)
                                )
                            }
                        )
                        text(class = "telemetry__path") {{move || path_label(ctrl.path.get())}}
                        text(
                            class = "telemetry__drops",
                            class:drops-nonzero = move || ctrl.dropped.get() > 0
                        ) {
                            {move || format!("{} dropped", ctrl.dropped.get())}
                        }
                    }

                    control(
                        class = "icon-btn",
                        tabindex = Focus::Sequential,
                        a11y:role = Role::Button,
                        a11y:label = "Toggle fullscreen",
                        on:click = move |_| window.with_value(toggle_fullscreen)
                    ) {
                        if move || window.with_value(|w| w.fullscreen().get().is_some()) {
                            vector(class = "icon", prop:svg = ICON_FS_EXIT)
                        } else {
                            vector(class = "icon", prop:svg = ICON_FS_ENTER)
                        }
                    }
                }
            }

            if move || ctrl.menu_open.get() {
                column(class = "popover", node_ref = popover_ref) {
                    column(class = "menu-section") {
                        label(class = "menu-heading") {"Speed"}
                        row(class = "speed-pills") {
                            for rate in move || SPEEDS, key = |r: &f64| (*r * 100.0) as i32 {
                                control(
                                    class = "speed-pill",
                                    class:pill-active = move || (ctrl.speed.get() - rate).abs() < 0.01,
                                    on:click = move |_| ctrl.set_speed(rate)
                                ) {
                                    text(class = "speed-pill__label") {{format_speed(rate)}}
                                }
                            }
                        }
                    }

                    if move || !ctrl.meta.get().audio_tracks.is_empty() {
                        column(class = "menu-section") {
                            label(class = "menu-heading") {"Audio"}
                            control(
                                class = "menu-item",
                                class:menu-active = move || ctrl.selection.get().audio.is_none(),
                                on:click = move |_| ctrl.select_audio(None)
                            ) {
                                box(class = "menu-item__check") {
                                    if move || ctrl.selection.get().audio.is_none() {
                                        vector(class = "icon icon--xs", prop:svg = ICON_CHECK)
                                    }
                                }
                                text(class = "menu-item__label") {"Off"}
                            }
                            for entry in move || ctrl.meta.get().audio_tracks, key = |e: &(videox::AudioTrackId, String)| e.0 {
                                control(
                                    class = "menu-item",
                                    class:menu-active = move || ctrl.selection.get().audio == Some(entry.0),
                                    on:click = move |_| ctrl.select_audio(Some(entry.0))
                                ) {
                                    box(class = "menu-item__check") {
                                        if move || ctrl.selection.get().audio == Some(entry.0) {
                                            vector(class = "icon icon--xs", prop:svg = ICON_CHECK)
                                        }
                                    }
                                    text(class = "menu-item__label") {{entry.1.clone()}}
                                }
                            }
                        }
                    }

                    if move || {
                        !ctrl.meta.get().subtitle_tracks.is_empty()
                            || ctrl.external_sub.get().is_some()
                    } {
                        column(class = "menu-section") {
                            label(class = "menu-heading") {"Subtitles"}
                            control(
                                class = "menu-item",
                                class:menu-active = move || {
                                    ctrl.selection.get().subtitle.is_none()
                                        && ctrl.external_sub.get().is_none()
                                },
                                on:click = move |_| ctrl.select_subtitle(None)
                            ) {
                                box(class = "menu-item__check") {
                                    if move || {
                                        ctrl.selection.get().subtitle.is_none()
                                            && ctrl.external_sub.get().is_none()
                                    } {
                                        vector(class = "icon icon--xs", prop:svg = ICON_CHECK)
                                    }
                                }
                                text(class = "menu-item__label") {"Off"}
                            }
                            if move || ctrl.external_sub.get().is_some() {
                                row(class = "menu-item menu-active") {
                                    box(class = "menu-item__check") {
                                        vector(class = "icon icon--xs", prop:svg = ICON_CHECK)
                                    }
                                    text(class = "menu-item__label") {
                                        {move || ctrl.external_sub.get().unwrap_or_default()}
                                    }
                                }
                            }
                            for entry in move || ctrl.meta.get().subtitle_tracks, key = |e: &(videox::SubtitleTrackId, String)| e.0 {
                                control(
                                    class = "menu-item",
                                    class:menu-active = move || {
                                        ctrl.selection.get().subtitle == Some(entry.0)
                                            && ctrl.external_sub.get().is_none()
                                    },
                                    on:click = move |_| ctrl.select_subtitle(Some(entry.0))
                                ) {
                                    box(class = "menu-item__check") {
                                        if move || {
                                            ctrl.selection.get().subtitle == Some(entry.0)
                                                && ctrl.external_sub.get().is_none()
                                        } {
                                            vector(class = "icon icon--xs", prop:svg = ICON_CHECK)
                                        }
                                    }
                                    text(class = "menu-item__label") {{entry.1.clone()}}
                                }
                            }
                            row(class = "delay-row") {
                                text(class = "delay-row__label") {"Delay"}
                                spacer()
                                control(
                                    class = "delay-btn",
                                    on:click = move |_| ctrl.adjust_sub_delay(-100)
                                ) {
                                    text(class = "delay-btn__text") {"-0.1s"}
                                }
                                control(
                                    class = "delay-val",
                                    on:click = move |_| ctrl.set_sub_delay(0)
                                ) {
                                    text(class = "delay-val__text") {
                                        {move || format_delay_ms(ctrl.sub_delay_ms.get())}
                                    }
                                }
                                control(
                                    class = "delay-btn",
                                    on:click = move |_| ctrl.adjust_sub_delay(100)
                                ) {
                                    text(class = "delay-btn__text") {"+0.1s"}
                                }
                            }
                        }
                    }

                    if move || !ctrl.meta.get().chapters.is_empty() {
                        column(class = "menu-section") {
                            label(class = "menu-heading") {"Chapters"}
                            for entry in move || ctrl.meta.get().chapters, key = |e: &(usize, i64, String, String)| e.0 {
                                control(
                                    class = "menu-item",
                                    class:menu-active = move || active_chapter.get() == Some(entry.0),
                                    on:click = move |_| ctrl.jump_chapter(entry.0)
                                ) {
                                    box(class = "menu-item__check") {
                                        if move || active_chapter.get() == Some(entry.0) {
                                            vector(class = "icon icon--xs", prop:svg = ICON_CHECK)
                                        }
                                    }
                                    text(class = "menu-item__label") {{entry.2.clone()}}
                                    spacer()
                                    text(class = "menu-item__meta") {{entry.3.clone()}}
                                }
                            }
                        }
                    }

                    if move || !ctrl.meta.get().variants.is_empty() {
                        column(class = "menu-section") {
                            label(class = "menu-heading") {"Quality"}
                            control(
                                class = "menu-item",
                                class:menu-active = move || ctrl.quality.get() == Quality::Auto,
                                on:click = move |_| ctrl.set_quality(Quality::Auto)
                            ) {
                                box(class = "menu-item__check") {
                                    if move || ctrl.quality.get() == Quality::Auto {
                                        vector(class = "icon icon--xs", prop:svg = ICON_CHECK)
                                    }
                                }
                                text(class = "menu-item__label") {"Auto"}
                            }
                            for variant in move || ctrl.meta.get().variants, key = |v: &(videox::VideoTrackId, String)| v.0 {
                                control(
                                    class = "menu-item",
                                    class:menu-active = move || ctrl.quality.get() == Quality::Fixed(variant.0),
                                    on:click = move |_| ctrl.set_quality(Quality::Fixed(variant.0))
                                ) {
                                    box(class = "menu-item__check") {
                                        if move || ctrl.quality.get() == Quality::Fixed(variant.0) {
                                            vector(class = "icon icon--xs", prop:svg = ICON_CHECK)
                                        }
                                    }
                                    text(class = "menu-item__label") {{variant.1.clone()}}
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

const SHEET: &str = css!(
    ":root {
        background-color: #060709;
        color: #eef1f6;
        font-family: sans-serif;
        width: 100%;
        height: 100%;
        user-select: none;
    }

    .player {
        position: relative;
        width: 100%;
        height: 100%;
        background-color: #060709;
    }

    .player:state(drag-over) .stage {
        box-shadow: inset 0 0 0 2px #38bdf8;
    }

    .stage {
        flex: 1;
        min-height: 0;
        width: 100%;
        display: flex;
        align-items: center;
        justify-content: center;
        overflow: hidden;
        background-color: #060709;
    }

    .video {
        width: 100%;
        max-width: 100%;
        max-height: 100%;
        aspect-ratio: 16 / 9;
    }

    .hud {
        position: absolute;
        top: 14px;
        left: 14px;
        padding: 10px 12px;
        gap: 5px;
        min-width: 260px;
        border-radius: 10px;
        border: 1px solid #262e3d;
        background-color: rgba(14, 17, 23, 0.86);
        box-shadow: 0 12px 28px rgba(0, 0, 0, 0.5);
        pointer-events: none;
    }

    .hud__title {
        font-size: 13px;
        font-weight: 600;
        color: #eef1f6;
        padding-bottom: 3px;
        border-bottom: 1px solid #232a38;
    }

    .hud__row {
        gap: 10px;
        align-items: center;
    }

    .hud__key {
        width: 72px;
        font-size: 12px;
        color: #7d879b;
    }

    .hud__val {
        font-size: 12px;
        color: #d7dce6;
    }

    .notice {
        position: absolute;
        top: 14px;
        right: 14px;
        padding: 7px 12px;
        border-radius: 8px;
        border: 1px solid #262e3d;
        background-color: rgba(17, 20, 27, 0.88);
        box-shadow: 0 10px 24px rgba(0, 0, 0, 0.45);
        pointer-events: none;
    }

    .notice__text {
        font-size: 12px;
        font-weight: 500;
        color: #eef1f6;
    }

    .deck {
        width: 100%;
        flex: none;
        background-color: #111318;
        border-top: 1px solid #1f242e;
    }

    /* Precision timeline rail across the top of the deck */
    .timeline {
        position: relative;
        width: 100%;
        height: 18px;
        padding: 4px 14px 0 14px;
        display: flex;
        flex-direction: row;
        align-items: center;
        cursor: pointer;
        outline: none;
    }

    .timeline__tooltip {
        position: absolute;
        left: var(--hover-x, 50%);
        bottom: 22px;
        transform: translateX(-50%);
        width: 210px;
        max-width: 95%;
        box-sizing: border-box;
        align-items: center;
        gap: 5px;
        padding: 6px;
        border-radius: 8px;
        border: 1px solid #283040;
        background-color: rgba(16, 20, 27, 0.94);
        box-shadow: 0 6px 16px rgba(0, 0, 0, 0.45);
        pointer-events: none;
    }

    .timeline__preview {
        flex: none;
        border-radius: 4px;
        pointer-events: none;
    }

    .timeline__tooltip-text {
        max-width: 100%;
        overflow: hidden;
        text-overflow: ellipsis;
        font-size: 12px;
        font-weight: 500;
        color: #eef1f6;
        white-space: nowrap;
    }

    .timeline__rail {
        position: relative;
        width: 100%;
        height: 14px;
        display: flex;
        flex-direction: row;
        align-items: center;
    }

    .timeline-disabled {
        cursor: default;
        opacity: 0.45;
    }

    .timeline__track {
        position: relative;
        width: 100%;
        height: 4px;
        border-radius: 999px;
        background-color: #262c38;
        overflow: hidden;
        transition-property: height;
        transition-duration: 120ms;
    }

    .timeline:hover .timeline__track,
    .timeline-scrubbing .timeline__track {
        height: 6px;
    }

    .timeline__fill {
        height: 100%;
        width: var(--seek, 0%);
        border-radius: 999px;
        background-color: #38bdf8;
    }

    .timeline__chapter {
        position: absolute;
        top: 0;
        bottom: 0;
        width: 2px;
        margin-left: -1px;
        background-color: #111318;
        opacity: 0.9;
        pointer-events: none;
    }

    .timeline__thumb {
        position: absolute;
        left: var(--seek, 0%);
        width: 12px;
        height: 12px;
        margin-left: -6px;
        border-radius: 999px;
        background-color: #f4f7fb;
        border: 2px solid #38bdf8;
        box-shadow: 0 1px 6px rgba(0, 0, 0, 0.55);
        transform: scale(0.78);
        opacity: 0;
        pointer-events: none;
        transition-property: opacity, transform;
        transition-duration: 120ms;
    }

    .timeline:hover .timeline__thumb,
    .timeline:focus-visible .timeline__thumb,
    .timeline-scrubbing .timeline__thumb {
        opacity: 1;
        transform: scale(1);
    }

    .controls {
        align-items: center;
        gap: 8px;
        padding: 4px 14px 10px 10px;
    }

    .chapter-nav {
        align-items: center;
        gap: 2px;
    }

    .icon-btn {
        width: 32px;
        height: 32px;
        display: flex;
        align-items: center;
        justify-content: center;
        border-radius: 8px;
        color: #c9d0dc;
        cursor: pointer;
        outline: none;
        transition-property: background-color, color;
        transition-duration: 100ms;
    }

    .icon-btn--sm {
        width: 28px;
        height: 28px;
    }

    .icon-btn:hover {
        background-color: #1c212c;
        color: #ffffff;
    }

    .icon-btn:focus-visible {
        box-shadow: 0 0 0 2px #38bdf8;
    }

    .icon-btn--play {
        color: #f5f7fb;
    }

    .icon-active {
        color: #38bdf8;
        background-color: #162230;
    }

    .icon-active:hover {
        color: #7dd3fc;
        background-color: #1b2b3d;
    }

    .icon {
        width: 18px;
        height: 18px;
    }

    .icon--play {
        width: 20px;
        height: 20px;
    }

    .icon--sm {
        width: 16px;
        height: 16px;
    }

    .icon--xs {
        width: 14px;
        height: 14px;
    }

    .timecode {
        align-items: center;
        padding-left: 4px;
    }

    .timecode__pair {
        align-items: center;
        gap: 5px;
    }

    .timecode__live {
        align-items: center;
        gap: 7px;
    }

    .live-dot {
        width: 7px;
        height: 7px;
        border-radius: 999px;
        background-color: #38bdf8;
    }

    .timecode__current {
        font-size: 13px;
        font-weight: 500;
        color: #eef1f6;
    }

    .timecode__sep {
        font-size: 12px;
        color: #5a6375;
    }

    .timecode__total {
        font-size: 13px;
        color: #8a93a6;
    }

    .volume {
        align-items: center;
        gap: 2px;
    }

    .volume__slider {
        width: 82px;
        height: 24px;
        padding: 0 6px;
        display: flex;
        flex-direction: row;
        align-items: center;
        cursor: pointer;
        outline: none;
    }

    .volume__rail {
        position: relative;
        width: 100%;
        height: 14px;
        display: flex;
        flex-direction: row;
        align-items: center;
    }

    .volume__track {
        position: relative;
        width: 100%;
        height: 4px;
        border-radius: 999px;
        background-color: #262c38;
        overflow: hidden;
    }

    .volume__fill {
        height: 100%;
        width: var(--vol, 100%);
        border-radius: 999px;
        background-color: #d7dce6;
    }

    .volume__slider:hover .volume__fill,
    .volume-dragging .volume__fill {
        background-color: #38bdf8;
    }

    .volume__thumb {
        position: absolute;
        left: var(--vol, 100%);
        width: 11px;
        height: 11px;
        margin-left: -5.5px;
        border-radius: 999px;
        background-color: #eef1f6;
        box-shadow: 0 1px 4px rgba(0, 0, 0, 0.45);
        pointer-events: none;
    }

    .speed-btn {
        height: 28px;
        min-width: 38px;
        padding: 0 8px;
        display: flex;
        align-items: center;
        justify-content: center;
        border-radius: 7px;
        border: 1px solid #252b37;
        background-color: #161a22;
        color: #c9d0dc;
        cursor: pointer;
        outline: none;
    }

    .speed-btn:hover {
        background-color: #1d222d;
        border-color: #323a4b;
        color: #ffffff;
    }

    .speed-active {
        background-color: #162331;
        border-color: #38bdf8;
        color: #7dd3fc;
    }

    .speed-btn__label {
        font-size: 12px;
        font-weight: 500;
    }

    .tracks-btn {
        height: 28px;
        padding: 0 9px;
        display: flex;
        flex-direction: row;
        align-items: center;
        gap: 6px;
        border-radius: 7px;
        border: 1px solid #252b37;
        background-color: #161a22;
        color: #d7dce6;
        cursor: pointer;
        outline: none;
        transition-property: background-color, border-color, color;
        transition-duration: 100ms;
    }

    .tracks-btn:hover {
        background-color: #1d222d;
        border-color: #323a4b;
        color: #ffffff;
    }

    .tracks-open {
        background-color: #1a2330;
        border-color: #38bdf8;
        color: #ffffff;
    }

    .tracks-btn:focus-visible {
        box-shadow: 0 0 0 2px #38bdf8;
    }

    .tracks-btn__label {
        font-size: 12px;
        font-weight: 500;
    }

    .tracks-btn__chevron {
        color: #8a93a6;
        transition-property: transform;
        transition-duration: 120ms;
    }

    .tracks-open .tracks-btn__chevron {
        transform: rotate(180deg);
        color: #38bdf8;
    }

    .telemetry {
        display: flex;
        flex-direction: row;
        align-items: center;
        gap: 7px;
        padding: 0 8px;
        height: 28px;
        border-radius: 7px;
        background-color: #161a22;
        border: 1px solid #1f242e;
        cursor: pointer;
        outline: none;
    }

    .telemetry:hover {
        border-color: #313a4b;
        background-color: #1b202a;
    }

    .telemetry-open {
        border-color: #38bdf8;
        background-color: #162230;
    }

    .telemetry__dot {
        width: 7px;
        height: 7px;
        border-radius: 999px;
        background-color: #6b7486;
    }

    .dot-hw {
        background-color: #34d399;
    }

    .dot-warn {
        background-color: #fbbf24;
    }

    .telemetry__path {
        font-size: 12px;
        color: #c5ccd9;
    }

    .telemetry__drops {
        font-size: 12px;
        color: #7d879b;
    }

    .drops-nonzero {
        color: #fbbf24;
    }

    .popover {
        position: absolute;
        right: 14px;
        bottom: 62px;
        min-width: 264px;
        max-width: 340px;
        max-height: 400px;
        overflow: auto;
        padding: 8px;
        gap: 10px;
        border-radius: 10px;
        border: 1px solid #283040;
        background-color: #161a22;
        box-shadow: 0 18px 40px rgba(0, 0, 0, 0.6);
    }

    .menu-section {
        gap: 2px;
    }

    .menu-heading {
        font-size: 12px;
        font-weight: 600;
        color: #7d879b;
        padding: 3px 8px;
    }

    .speed-pills {
        gap: 4px;
        padding: 2px 6px 4px 6px;
        flex-wrap: wrap;
    }

    .speed-pill {
        padding: 4px 8px;
        border-radius: 6px;
        background-color: #1c222e;
        color: #c9d0dc;
        cursor: pointer;
    }

    .speed-pill:hover {
        background-color: #252c3b;
        color: #ffffff;
    }

    .pill-active {
        background-color: #1b3145;
        color: #7dd3fc;
    }

    .speed-pill__label {
        font-size: 12px;
        font-weight: 500;
    }

    .menu-item {
        display: flex;
        flex-direction: row;
        align-items: center;
        gap: 8px;
        padding: 6px 8px;
        border-radius: 6px;
        color: #d7dce6;
        cursor: pointer;
    }

    .menu-item:hover {
        background-color: #212735;
        color: #ffffff;
    }

    .menu-active {
        background-color: #1b2838;
        color: #eef1f6;
    }

    .menu-item__check {
        width: 14px;
        height: 14px;
        display: flex;
        align-items: center;
        justify-content: center;
        color: #38bdf8;
        flex: none;
    }

    .menu-item__label {
        font-size: 13px;
    }

    .menu-item__meta {
        font-size: 12px;
        color: #7d879b;
        padding-left: 12px;
    }

    .delay-row {
        align-items: center;
        gap: 6px;
        padding: 6px 8px 2px 8px;
    }

    .delay-row__label {
        font-size: 12px;
        color: #8a93a6;
    }

    .delay-btn {
        padding: 3px 7px;
        border-radius: 5px;
        background-color: #1e2430;
        color: #d7dce6;
        cursor: pointer;
    }

    .delay-btn:hover {
        background-color: #283040;
        color: #ffffff;
    }

    .delay-btn__text {
        font-size: 12px;
    }

    .delay-val {
        min-width: 44px;
        padding: 3px 6px;
        display: flex;
        justify-content: center;
        border-radius: 5px;
        background-color: #11141b;
        color: #eef1f6;
        cursor: pointer;
    }

    .delay-val__text {
        font-size: 12px;
        font-weight: 500;
    }

    .error-view {
        width: 100%;
        height: 100%;
        align-items: center;
        justify-content: center;
        gap: 6px;
        padding: 24px;
        background-color: #0b0d12;
    }

    .error-view__title {
        font-size: 16px;
        font-weight: 600;
        color: #eef1f6;
    }

    .error-view__detail {
        font-size: 13px;
        color: #8a93a6;
    }"
);

fn main() -> anyhow::Result<()> {
    videox_examples::init_logging();
    let instance = w::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let output = output(&adapter)?;
    let gpu = Gpu::from_existing(
        instance,
        adapter,
        output.device().clone(),
        output.queue().clone(),
    );
    let graphics = SharedGraphics::with_gpu(gpu);
    let display = Arc::new(Mutex::new(Display::default()));
    let timing = display.clone();
    let source = url();
    let title = format!("{} • zgui", display_name(&source));

    app()
        .with_title(title)
        .with_size(1040.0, 640.0)
        .with_stylesheet(SHEET)
        .with_renderer(Box::new(move |surface, target| {
            let window = surface.clone().gpu_shared().ok_or_else(|| {
                zgui_platform::PlatformError::Backend("missing native surface".into())
            })?;
            let pacing = match surface.present_pacing() {
                zgui_platform::PresentPacing::Platform => PresentPacing::Platform,
                _ => PresentPacing::Display,
            };
            timing.lock().unwrap().surface = Some(Arc::downgrade(surface));
            let times = timing.clone();
            let notify = surface.clone();
            let mut renderer = graphics.renderer_for_surface(
                target,
                window,
                pacing,
                Some(Box::new(move |t| {
                    times.lock().unwrap().before_present();
                    notify.pre_present_frame(t.size, f64::from(t.scale.get()));
                })),
            )?;
            if pacing == PresentPacing::Platform {
                let gate = surface.clone();
                renderer.set_present_gate(Box::new(move || gate.present_now()));
            }
            renderer.set_crops_buffers(surface.crops_buffers());
            zgui_render_vector_vello::attach(&mut renderer, target.size);
            Ok(Box::new(renderer))
        }))
        .run(
            move || match video(output.clone(), display.clone(), &source) {
                Ok((handle, ctrl)) => Either::Left(view! { PlayerView(handle, ctrl) }.into_view()),
                Err(error) => {
                    let message = format!("{error:#}");
                    eprintln!("Opening video failed: {message}");
                    Either::Right(
                        view! {
                            column(class = "error-view") {
                                label(class = "error-view__title") {"Could not open video"}
                                label(class = "error-view__detail") {{message}}
                            }
                        }
                        .into_view(),
                    )
                }
            },
        )?;
    Ok(())
}
