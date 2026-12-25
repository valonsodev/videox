//! The player and its presentation clock.

use crate::{
    Error, Event, Location, PlaybackError, PlaybackStats, PlayerBuilder,
    audio::{Sink, Sound},
    builder::Options,
    event::EventQueue,
    settings::{RenderSettings, SharedSettings},
    state::{Clock, Finish, Resume, State},
    thumbnail::{ThumbnailBuilder, ThumbnailDecoder},
    worker::{
        self, Handover, Job, LatestSender, Message, Rendered, SEEK_TOLERANCE, Shared, Start,
        same_device,
    },
};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, never};
use std::{
    fmt,
    path::Path,
    sync::{Arc, atomic::Ordering},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use videox_core::{
    AudioTrackId, Feedback, MediaInfo, Predictor, PresentationTiming, Selection, SubtitleDelay,
    SubtitleTrackId, Timestamp, TrackKind, Variant, VideoTrackId,
};
use videox_native::{Device, Frame, Interrupt, Source, SubtitleStyle};

/// Frames rendered ahead of presentation.
const QUEUED_FRAMES: usize = 4;
/// How long to wait before opening an audio device again.
const AUDIO_RETRY: Duration = Duration::from_secs(2);

/// How the player picks among adaptive streaming [`Variant`]s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Quality {
    /// Switch variants from measured throughput while playing.
    #[default]
    Auto,
    /// Stay on one variant.
    Fixed(VideoTrackId),
}

/// The audio output, which can come and go during playback.
enum Output {
    Open(Sink),
    /// A background thread opens the default device, which can block for seconds.
    Opening(Receiver<anyhow::Result<Sink>>),
    Closed {
        retry_at: Instant,
    },
}

/// The picture on screen, or the seek target until one arrives.
#[derive(Clone, Copy)]
struct Shown {
    /// Media time where the picture starts and ends.
    start: i64,
    end: i64,
    /// Settings it was rendered with. `None` until a picture arrives.
    revision: Option<u64>,
}

/// Plays one source. Poll it from the render thread.
///
/// A new player is paused and shows its first frame. All methods return
/// immediately except [`open`](Self::open).
pub struct Player {
    location: Location,
    info: MediaInfo,
    interrupt: Interrupt,
    options: Options,
    selection: Selection,
    external: Option<Arc<Path>>,
    quality: Quality,

    events: EventQueue,
    stats: PlaybackStats,
    predictor: Predictor,
    clock: Clock,
    state: State,
    shown: Shown,
    /// Duration of the last frame that had one.
    frame_duration: i64,
    /// Where this generation's audio ends. `None` while it is still decoding.
    audio_end: Option<i64>,
    /// When the audio clock last worked, or did not have to.
    audio_alive: Instant,
    /// The end was reported before this generation, which only redraws it.
    already_ended: bool,
    /// This generation starts with the picture before its target.
    stepping_back: bool,

    sound: Arc<Sound>,
    output: Output,

    // The current pipeline generation.
    /// Dropping this cancels the pipeline. `None` after a fatal error.
    cancel: Option<Sender<()>>,
    frames: Receiver<Rendered>,
    messages: Receiver<Message>,
    next: Option<Rendered>,
    handover: Arc<Handover>,

    shared: Arc<Shared>,
    /// Taken on drop to stop the worker.
    jobs: Option<LatestSender<Job>>,
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player")
            .field("location", &self.location)
            .field("selection", &self.selection)
            .field("quality", &self.quality)
            .field("playing", &self.is_playing())
            .field("ended", &self.is_ended())
            .field("position", &self.position())
            .finish_non_exhaustive()
    }
}

/// Opening and inspecting a source.
impl Player {
    /// Open a file or URL with CPU RGBA frames and default audio playback.
    /// Equivalent to `Player::builder(location).open()`.
    pub fn open(location: impl Into<Location>) -> Result<Self, Error> {
        Self::builder(location).open()
    }
    /// Configure a player for a file or URL.
    pub fn builder(location: impl Into<Location>) -> PlayerBuilder {
        PlayerBuilder::new(location.into())
    }

    pub(crate) fn start(
        location: Location,
        options: Options,
        settings: RenderSettings,
    ) -> Result<Self, Error> {
        let url = location.to_ffmpeg()?;
        let source = Source::open_with_headers(&url, options.headers.to_ffmpeg().as_deref())
            .map_err(Error::open)?;
        let interrupt = source.interrupt();
        let info = source.info();
        let mut selection = info.default_selection().ok_or(Error::NoVideo)?;
        if !options.audio {
            selection.audio = None;
        }
        let now = Instant::now();
        let mut events = EventQueue::default();
        let sound = Arc::<Sound>::default();
        let mut output = Output::Closed {
            retry_at: now + AUDIO_RETRY,
        };
        if selection.audio.is_some() {
            match Sink::open(sound.clone()) {
                Ok(sink) => output = Output::Open(sink),
                Err(e) => events.warn(format!("silent playback: {e:#}")),
            }
        }
        let (jobs, worker) = worker::start(source)?;
        let mut player = Self {
            location,
            info,
            interrupt,
            options,
            selection,
            external: None,
            quality: Quality::Auto,
            events,
            stats: PlaybackStats::default(),
            predictor: Predictor::default(),
            clock: Clock::new(now),
            state: State::default(),
            shown: Shown {
                start: 0,
                end: 0,
                revision: None,
            },
            frame_duration: 40_000,
            audio_end: None,
            audio_alive: now,
            already_ended: false,
            stepping_back: false,
            sound,
            output,
            cancel: None,
            frames: never(),
            messages: never(),
            next: None,
            handover: Arc::default(),
            shared: Arc::new(Shared {
                settings: SharedSettings::new(settings),
                ..Shared::default()
            }),
            jobs: Some(jobs),
            worker: Some(worker),
        };
        player.restart(0, Start::Open);
        Ok(player)
    }

    /// The location this player was opened from.
    #[must_use]
    pub fn location(&self) -> &Location {
        &self.location
    }
    /// Container metadata probed when the player was opened.
    #[must_use]
    pub fn info(&self) -> &MediaInfo {
        &self.info
    }
    /// Container duration, when known.
    #[must_use]
    pub fn duration(&self) -> Option<Duration> {
        self.info.duration
    }
    /// Whether [`seek`](Self::seek), [`seek_to_chapter`](Self::seek_to_chapter)
    /// and [`step_backward`](Self::step_backward) are available.
    #[must_use]
    pub fn is_seekable(&self) -> bool {
        self.info.seekable
    }
    /// Cumulative playback counters.
    #[must_use]
    pub fn stats(&self) -> &PlaybackStats {
        &self.stats
    }
    /// Take the oldest pending event.
    pub fn event(&mut self) -> Option<Event> {
        self.events.pop()
    }
    /// Configure an independent, lazy thumbnail decoder with the current
    /// location, video track, HTTP headers and native device. Create another one
    /// after changing any of them.
    pub fn thumbnails(&self) -> ThumbnailBuilder {
        ThumbnailDecoder::builder(self.location.clone())
            .video(self.selection.video)
            .headers(self.options.headers.clone())
            .device(self.options.device.clone())
    }
}

/// Playback controls.
impl Player {
    /// Whether playback is running, including while waiting for the first frame.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.state.running()
    }
    /// Whether playback reached the end. On seekable sources, [`play`](Self::play) rewinds.
    #[must_use]
    pub fn is_ended(&self) -> bool {
        self.state.ended() || self.already_ended
    }
    /// The playhead. Never before the origin.
    #[must_use]
    pub fn position(&self) -> Timestamp {
        Timestamp::from_micros(self.time(Instant::now()).max(0))
    }

    /// Start or resume playback, cancelling any pending [`step_forward`](Self::step_forward).
    /// After the end, restarts from the beginning on seekable sources while
    /// non-seekable sources stay ended. After an [`Event::Error`], does nothing
    /// until a new pipeline starts, such as after a seek.
    pub fn play(&mut self) {
        if self.cancel.is_none() {
            return;
        }
        let seekable = self.info.seekable;
        let resume = if self.already_ended {
            seekable.then_some(Resume::Rewind)
        } else {
            self.state.resume(seekable)
        };
        let Some(resume) = resume else {
            return;
        };
        match resume {
            Resume::InPlace => {}
            Resume::Rewind => self.restart(0, Start::Seek),
            Resume::Resync => self.restart(self.clock.position().max(0), Start::Seek),
        }
        if self.cancel.is_some() && self.state.play() {
            self.clock.rebase(Instant::now());
            self.sound
                .playing
                .store(self.state.ready(), Ordering::Release);
        }
    }
    /// Pause playback, keeping the current frame.
    pub fn pause(&mut self) {
        self.halt();
        self.redraw_if_stale();
    }
    fn halt(&mut self) {
        let now = Instant::now();
        self.clock.set(now, self.time(now));
        self.state.pause();
        self.sound.playing.store(false, Ordering::SeqCst);
        self.sound.invalidate_clock();
    }

    /// Seek to a position, clamped to the source's duration. Accepts a
    /// [`Timestamp`] or a [`Duration`] from the origin. Keeps playing or stays
    /// paused. Past the last picture, that picture is shown.
    pub fn seek(&mut self, position: impl Into<Timestamp>) -> Result<(), Error> {
        self.ensure_seekable()?;
        let mut target = position.into().max(Timestamp::ZERO);
        if let Some(duration) = self.info.duration {
            target = target.min(duration.into());
        }
        self.restart(target.as_micros(), Start::Seek);
        Ok(())
    }
    /// Seek to the start of a chapter in [`MediaInfo::chapters`].
    pub fn seek_to_chapter(&mut self, index: usize) -> Result<(), Error> {
        let chapter = self.info.chapters.get(index);
        self.seek(chapter.ok_or(Error::UnknownChapter(index))?.start)
    }
    /// Pause if playing and advance by one decoded video frame. Calling
    /// [`play`](Self::play) or restarting playback cancels a pending step. After
    /// an [`Event::Error`], does nothing until a new pipeline starts.
    pub fn step_forward(&mut self) {
        if self.state.running() {
            self.halt();
        }
        if self.cancel.is_some() && !self.already_ended {
            self.state.step();
        }
    }
    /// Pause if playing and step back to the previous video frame, whatever the
    /// frame rate. Steps requested before the frame arrives add up, with their
    /// distance estimated from the last frame duration.
    pub fn step_backward(&mut self) -> Result<(), Error> {
        self.ensure_seekable()?;
        if self.state.running() {
            self.halt();
        }
        let mut target = self.shown.start.min(self.clock.position().max(0));
        if self.stepping_back && !self.state.ready() {
            target = target.saturating_sub(self.frame_duration).max(0);
        }
        self.restart(target, Start::StepBack);
        self.stepping_back = true;
        Ok(())
    }
    fn ensure_seekable(&self) -> Result<(), Error> {
        if self.info.seekable {
            Ok(())
        } else {
            Err(Error::NotSeekable)
        }
    }

    /// Requested playback rate.
    #[must_use]
    pub fn speed(&self) -> f64 {
        self.clock.speed
    }
    /// Clamp finite playback rates to 0.25 through 4.0. Ignore nonfinite rates.
    pub fn set_speed(&mut self, speed: f64) {
        let now = Instant::now();
        if let Some(speed) = self.clock.set_speed(now, self.time(now), speed) {
            self.sound.set_speed(speed);
        }
    }
    /// Output volume in `0.0..=1.0`.
    #[must_use]
    pub fn volume(&self) -> f32 {
        self.sound.volume()
    }
    /// Clamp finite volumes to `0.0..=1.0`. Ignore nonfinite values.
    pub fn set_volume(&mut self, volume: f32) {
        if volume.is_finite() {
            self.sound.set_volume(volume.clamp(0., 1.));
        }
    }
}

fn validate(info: &MediaInfo, selection: Selection) -> Result<(), Error> {
    let unknown = |kind, index| Err(Error::UnknownTrack { kind, index });
    let Selection {
        video,
        audio,
        subtitle,
    } = selection;
    if info.video_track(video).is_none() {
        return unknown(TrackKind::Video, video.index());
    }
    if let Some(id) = audio
        && info.audio_track(id).is_none()
    {
        return unknown(TrackKind::Audio, id.index());
    }
    if let Some(id) = subtitle
        && info.subtitle_track(id).is_none()
    {
        return unknown(TrackKind::Subtitle, id.index());
    }
    Ok(())
}

/// The audio track to play with the variant of this bitrate. Audio renditions
/// advertise the bitrate of the variant they are part of. Prefers the current
/// track, then one in the same language, so that a quality change never turns
/// into a language change when the variant offers both.
fn rendition(info: &MediaInfo, current: AudioTrackId, bitrate: u64) -> AudioTrackId {
    let playing = info.audio_track(current);
    let candidates = info.audio.iter().filter(|t| t.bitrate == Some(bitrate));
    // Of equally good candidates, `min_by_key` returns the first.
    let best = candidates.min_by_key(|t| {
        let same_language = playing.is_some_and(|p| p.language == t.language);
        let same_title = playing.is_some_and(|p| p.title == t.title);
        (t.id != current, !same_language, !same_title)
    });
    best.map_or(current, |t| t.id)
}

/// Track selection.
impl Player {
    /// The decoded streams.
    #[must_use]
    pub fn selection(&self) -> Selection {
        self.selection
    }
    /// Change the decoded streams while keeping the playhead. Fails without side
    /// effects if any track is unknown. The first audio track selected after
    /// opening with `audio(false)` also opens the audio output, asynchronously
    /// and once playing.
    pub fn select(&mut self, selection: Selection) -> Result<(), Error> {
        validate(&self.info, selection)?;
        if self.selection.subtitle != selection.subtitle {
            self.external = None;
        }
        if selection != self.selection {
            if self.selection.audio.is_none()
                && let Output::Closed { retry_at } = &mut self.output
            {
                *retry_at = Instant::now();
            }
            self.selection = selection;
            self.reconfigure();
        }
        Ok(())
    }
    /// Switch to another video track. This fixes the quality on adaptive streams
    /// only if you also call [`set_quality`](Self::set_quality).
    pub fn select_video(&mut self, video: VideoTrackId) -> Result<(), Error> {
        self.select(Selection {
            video,
            ..self.selection
        })
    }
    /// Switch the audio track, or disable audio with `None`.
    pub fn select_audio(&mut self, audio: Option<AudioTrackId>) -> Result<(), Error> {
        self.select(self.selection.with_audio(audio))
    }
    /// Switch the embedded subtitle track, or disable embedded subtitles with `None`.
    pub fn select_subtitle(&mut self, subtitle: Option<SubtitleTrackId>) -> Result<(), Error> {
        self.select(self.selection.with_subtitle(subtitle))
    }

    /// Render subtitles from a local file (for example ASS or SRT, up to
    /// 32 MiB) instead of the embedded track, which is deselected. Selecting
    /// any embedded subtitle track afterwards drops the file. Calling this again
    /// reloads it. Loading errors arrive as an [`Event::Warning`].
    pub fn set_external_subtitles(&mut self, path: impl AsRef<Path>) -> Result<(), Error> {
        let path = path.as_ref();
        if path.to_str().is_none() {
            return Err(Error::InvalidPath(path.to_owned()));
        }
        // External subtitles replace the embedded track, so selecting any
        // embedded track afterwards counts as a change and drops the file.
        self.selection.subtitle = None;
        self.external = Some(path.into());
        self.reconfigure();
        Ok(())
    }
    /// Stop rendering the external subtitle file, if any.
    pub fn clear_external_subtitles(&mut self) {
        if self.external.take().is_some() {
            self.reconfigure();
        }
    }
    /// The external subtitle file being rendered.
    #[must_use]
    pub fn external_subtitles(&self) -> Option<&Path> {
        self.external.as_deref()
    }

    /// Adaptive streaming renditions, which are the video tracks with an
    /// advertised bitrate.
    #[must_use]
    pub fn variants(&self) -> Vec<Variant> {
        self.info.variants().collect()
    }
    /// The variant selection policy.
    #[must_use]
    pub fn quality(&self) -> Quality {
        self.quality
    }
    /// Choose a variant policy. [`Quality::Fixed`] switches immediately.
    pub fn set_quality(&mut self, quality: Quality) -> Result<(), Error> {
        if let Quality::Fixed(video) = quality {
            self.switch(video)?;
        }
        self.quality = quality;
        Ok(())
    }
    fn switch(&mut self, video: VideoTrackId) -> Result<(), Error> {
        let bitrate = self.info.video_track(video).and_then(|t| t.bitrate);
        let bitrate = bitrate.ok_or(Error::UnknownVariant(video))?;
        if video != self.selection.video {
            let mut selection = Selection {
                video,
                ..self.selection
            };
            selection.audio = selection.audio.map(|a| rendition(&self.info, a, bitrate));
            self.select(selection)?;
            self.events.push(Event::QualityChanged(video));
        }
        Ok(())
    }
}

/// Render settings. While paused on a seekable source, a change also renders
/// the current picture again. The new frame arrives like any other one.
impl Player {
    /// Current subtitle offset.
    #[must_use]
    pub fn subtitle_delay(&self) -> SubtitleDelay {
        self.shared.settings.get(|s| s.subtitle_delay)
    }
    /// Show subtitles earlier or later, without a pause in playback.
    pub fn set_subtitle_delay(&mut self, delay: impl Into<SubtitleDelay>) {
        let delay = delay.into();
        self.shared.settings.set(|s| &mut s.subtitle_delay, delay);
        self.redraw_if_stale();
    }
    /// The viewer style for plain text subtitles, if any.
    #[must_use]
    pub fn subtitle_style(&self) -> Option<SubtitleStyle> {
        self.shared.settings.get(|s| s.subtitle_style.clone())
    }
    /// Restyle plain text subtitles (SRT, WebVTT and similar) without a pause in
    /// playback, or restore each track's own style with `None`. ASS and SSA
    /// tracks keep their author's styles, and picture subtitles are unchanged.
    pub fn set_subtitle_style(&mut self, style: Option<SubtitleStyle>) {
        self.shared.settings.set(|s| &mut s.subtitle_style, style);
        self.redraw_if_stale();
    }
    /// The output size set with [`set_output_size`](Self::set_output_size).
    #[must_use]
    pub fn output_size(&self) -> Option<(u32, u32)> {
        self.shared.settings.get(|s| s.output_size)
    }
    /// Set the physical size of the coded video content box in `1..=16384`, or
    /// return to the source resolution with `None`. The host applies
    /// [`VideoFormat::rotation`](crate::VideoFormat::rotation) and the aspect
    /// ratio during display.
    pub fn set_output_size(&mut self, size: Option<(u32, u32)>) -> Result<(), Error> {
        if let Some((w, h)) = size {
            Error::size(w, h)?;
        }
        self.shared.settings.set(|s| &mut s.output_size, size);
        self.redraw_if_stale();
        Ok(())
    }
    /// Replace a lost device immediately. On non-seekable inputs, replay
    /// compressed packets from a recent keyframe when available.
    pub fn set_output(&mut self, device: Option<Arc<Device>>, hdr: bool) {
        if same_device(&self.options.device, &device) && self.options.hdr == hdr {
            return;
        }
        self.options.device = device;
        self.options.hdr = hdr;
        let target = self.resume_point();
        if self.info.seekable {
            self.restart_in_place(target, Start::Seek);
        } else if self.state.advancing() {
            // A predicted refresh may have selected a frame ahead of the clock.
            self.restart_in_place(target.max(self.shown.end), Start::Replay);
        } else {
            self.restart_in_place(target, Start::Replay);
        }
    }

    /// Render a paused picture again if the settings changed since. One redraw
    /// runs at a time, so continuous changes update the picture at the rate the
    /// decoder keeps up with.
    fn redraw_if_stale(&mut self) {
        let current = self.shared.settings.revision();
        if self.info.seekable
            && self.cancel.is_some()
            && !self.state.running()
            && !self.state.step_pending()
            && self.shown.revision.is_some_and(|r| r != current)
        {
            self.restart_in_place(self.resume_point(), Start::Seek);
        }
    }
}

/// Pipeline management.
impl Player {
    /// Replace the pipeline with one that starts at `target`.
    fn restart(&mut self, target: i64, start: Start) {
        self.shared.playhead.store(i64::MIN, Ordering::Release);
        // SeqCst pairs with the audio callback's offset check.
        self.sound.playing.store(false, Ordering::SeqCst);
        let generation = self.sound.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Interrupting a read on a non-seekable transport can permanently
        // close the only connection. Let that read finish during replacement.
        if start.seeks() {
            self.interrupt.set(true);
        }
        self.sound.invalidate_clock();
        self.next = None;
        self.state.restart();
        self.shown = Shown {
            start: target,
            end: target,
            revision: None,
        };
        self.audio_end = None;
        self.already_ended = false;
        self.stepping_back = false;
        self.clock.set(Instant::now(), target);
        self.predictor = Predictor::default();
        self.handover = Arc::default();
        // Replacing these ends also cancels the previous pipeline.
        let (cancel, cancelled) = bounded(0);
        self.cancel = Some(cancel);
        let (frames, rx) = bounded(QUEUED_FRAMES);
        self.frames = rx;
        let (events, rx) = bounded(16);
        self.messages = rx;
        let job = Job {
            generation,
            target,
            start,
            tracks: self.selection,
            external: self.external.clone(),
            device: self.options.device.clone(),
            hdr: self.options.hdr,
            audio: match &self.output {
                Output::Open(sink) => Some(sink.feed.clone()),
                _ => None,
            },
            sound: self.sound.clone(),
            shared: self.shared.clone(),
            handover: self.handover.clone(),
            frames,
            events,
            cancel: cancelled,
            wake: self.options.wake.clone(),
            variants: self.variants(),
            live: !self.info.seekable,
        };
        if self
            .jobs
            .as_ref()
            .is_none_or(|jobs| jobs.send(job).is_err())
        {
            self.fail(PlaybackError::WorkerStopped);
        }
    }

    /// Restart without moving. An ended player stays ended, without reporting
    /// the end again.
    fn restart_in_place(&mut self, target: i64, start: Start) {
        let ended = self.is_ended();
        self.restart(target, start);
        self.already_ended = ended;
    }

    /// Continue with the current selection and audio output.
    fn reconfigure(&mut self) {
        if self.info.seekable {
            self.restart_in_place(self.resume_point(), Start::Seek);
        } else {
            // Finish already queued live frames before replacing the decoders.
            self.handover.request(self.selection.video);
        }
    }

    /// The position a replacement pipeline starts at so that the picture stays.
    fn resume_point(&self) -> i64 {
        let now = self.time(Instant::now());
        // While paused, the playhead can sit inside the picture. Frames start
        // at or after a target, so aim for the start of this one.
        if !self.state.advancing() && (self.shown.start..self.shown.end).contains(&now) {
            self.shown.start
        } else {
            now
        }
    }

    fn fail(&mut self, error: PlaybackError) {
        self.halt();
        self.interrupt.set(true);
        // Only a new generation can supply frames again. Disconnect both
        // queues so a late frame cannot re-anchor the clock after failure.
        self.cancel = None;
        self.next = None;
        self.frames = never();
        self.messages = never();
        self.stats.queued = 0;
        self.events.push(Event::Error(error));
    }

    /// Open, or replace, the audio output in the background. Video continues on
    /// the monotonic clock meanwhile.
    fn maintain_output(&mut self) {
        if self.state.ended() {
            return;
        }
        let now = Instant::now();
        match &self.output {
            Output::Open(_) if self.sound.failed.load(Ordering::Acquire) => {
                self.output = Output::Closed { retry_at: now };
                self.sound.invalidate_clock();
                self.events
                    .warn("audio output lost, retrying default device");
            }
            Output::Opening(result) => match result.try_recv() {
                Ok(Ok(sink)) => {
                    self.output = Output::Open(sink);
                    if self.selection.audio.is_some() {
                        self.reconfigure();
                    }
                }
                Err(TryRecvError::Empty) => {}
                _ => {
                    self.output = Output::Closed {
                        retry_at: now + AUDIO_RETRY,
                    }
                }
            },
            _ => {}
        }
        if let Output::Closed { retry_at } = self.output
            && now >= retry_at
            && self.selection.audio.is_some()
            && self.state.running()
        {
            self.sound.failed.store(false, Ordering::Release);
            let (sound, wake) = (self.sound.clone(), self.options.wake.clone());
            let (tx, rx) = bounded(1);
            let opening = std::thread::Builder::new()
                .name("video-audio-open".into())
                .spawn(move || {
                    if tx.send(Sink::open(sound)).is_ok() {
                        wake();
                    }
                });
            self.output = match opening {
                Ok(_) => Output::Opening(rx),
                Err(_) => Output::Closed {
                    retry_at: now + AUDIO_RETRY,
                },
            };
        }
    }
}

/// Presentation.
impl Player {
    /// Media time at `t`, from the audio clock when there is one.
    fn time(&self, t: Instant) -> i64 {
        if !self.state.advancing() {
            return self.clock.position();
        }
        self.sound
            .time(t)
            .map_or_else(|| self.clock.monotonic(t), |pts| pts.max(0))
    }

    /// Process worker messages. Returns `false` if the pipeline was replaced or
    /// failed.
    fn process_messages(&mut self) -> bool {
        while let Ok(message) = self.messages.try_recv() {
            match message {
                Message::Warning(s) => self.events.warn(s),
                Message::RetrySoftware(s) => {
                    self.events.warn(format!("{s}, retrying software"));
                    self.set_output(None, false);
                    return false;
                }
                Message::Error(e) => {
                    self.fail(e);
                    return false;
                }
                Message::Variant(video) => {
                    if self.state.running()
                        && self.quality == Quality::Auto
                        && self.handover.requested().is_none()
                    {
                        // The worker only suggests variants of this source.
                        let _ = self.switch(video);
                    }
                }
                Message::VideoEnd => self.state.end_of_video(),
                Message::AudioEnd(end) => self.audio_end = Some(end.unwrap_or(i64::MIN)),
            }
        }
        true
    }

    fn take_next(&mut self) -> Option<Rendered> {
        std::mem::replace(&mut self.next, self.frames.try_recv().ok())
    }

    /// Poll on the render thread, process worker messages, and return the frame
    /// due at the predicted refresh. Keep showing the previous image on `None`
    /// and drain [`event`](Self::event) after each call. Pass the returned frame
    /// ID to [`report_presented`](Self::report_presented). Frames use coded
    /// orientation, so the host applies
    /// [`VideoFormat::rotation`](crate::VideoFormat::rotation) and
    /// [`VideoFormat::display_aspect`](crate::VideoFormat::display_aspect).
    pub fn prepare_frame(&mut self, timing: PresentationTiming) -> Option<(u64, Frame)> {
        self.cancel.as_ref()?;
        self.maintain_output();
        let skipped = self.shared.skipped.swap(0, Ordering::AcqRel);
        self.stats.skipped_before_render += skipped;
        self.stats.dropped += skipped;
        if !self.process_messages() {
            return None;
        }

        let now = Instant::now();
        if self.next.is_none() {
            self.next = self.frames.try_recv().ok();
        }
        let starting = !self.state.ready();
        if starting
            && let Some(first) = &self.next
            && self.state.first_frame()
        {
            // Past the last picture that one is shown, but the playhead stays
            // at the seek target.
            let pts = first.frame.pts.as_micros();
            let target = self.clock.position();
            let early = pts.saturating_add(SEEK_TOLERANCE) < target;
            let past_the_end = early && !self.stepping_back;
            if early && self.stepping_back && !self.state.running() {
                self.state.stepped_back();
            }
            self.clock
                .set(now, if past_the_end { target } else { pts.max(0) });
            self.sound
                .playing
                .store(self.state.running(), Ordering::Release);
        }

        let audio = self.sound.clock(now);
        self.stats.audio_clock = audio.is_some();
        if audio.is_some() || !self.state.advancing() {
            self.audio_alive = now;
        }
        if self.state.advancing() {
            if let Some((pts, _)) = audio {
                self.clock.set(now, pts);
            }
            self.shared
                .playhead
                .store(self.clock.monotonic(now), Ordering::Release);
        }
        let predicted = self.predictor.predict(now, timing);
        let (target, speed) = if !self.state.advancing() {
            (self.clock.position(), self.clock.speed)
        } else if let Some((pts, speed)) = self.sound.clock(predicted) {
            (pts.max(0), speed)
        } else {
            (self.clock.monotonic(predicted), self.clock.speed)
        };
        let due = self.take_due(now, target, speed, starting, timing.refresh);

        self.stats.queued = self.frames.len() + usize::from(self.next.is_some());
        let idle = self.stats.queued == 0 && due.is_none();
        let time = self.time(now);
        match self.state.finish(
            idle,
            time >= self.shown.end,
            self.audio_over(now, time),
            self.handover.requested().is_some(),
        ) {
            Finish::No => {}
            Finish::Drain => {
                self.restart(self.shown.end, Start::Drain);
                return None;
            }
            Finish::End => {
                self.halt();
                self.clock
                    .set(now, self.clock.position().max(self.shown.end));
                self.state.end();
                if !std::mem::take(&mut self.already_ended) {
                    self.events.push(Event::Ended);
                }
            }
        }

        let Rendered { frame, revision } = due?;
        let pts = frame.pts.as_micros();
        let duration = i64::try_from(frame.duration.as_micros()).unwrap_or(i64::MAX);
        if duration > 0 {
            self.frame_duration = duration;
        }
        self.shown = Shown {
            start: pts.max(0),
            end: pts.saturating_add(duration.max(1)),
            revision: Some(revision),
        };
        let path = frame.path();
        if self.stats.path.replace(path) != Some(path) {
            self.events.push(Event::DecodePath(path));
        }
        self.stats.decoder = Some(frame.decoder);
        self.stats.frames += 1;
        self.stats.audio_clock_frames += u64::from(self.stats.audio_clock);
        self.stats.cost += frame.cost;
        let id = self.stats.frames;
        self.predictor
            .record(id, now, predicted, target.saturating_sub(pts));
        // The settings can have changed while this frame was on its way.
        self.redraw_if_stale();
        Some((id, frame))
    }

    /// Take the latest frame due at media time `target`, dropping those it
    /// replaces.
    fn take_due(
        &mut self,
        now: Instant,
        target: i64,
        speed: f64,
        starting: bool,
        refresh: Duration,
    ) -> Option<Rendered> {
        if self.state.step_pending() && !starting {
            let next = self.take_next()?;
            self.state.stepped();
            self.clock.set(now, next.frame.pts.as_micros().max(0));
            return Some(next);
        }
        let one_picture = starting || !self.state.running();
        let refresh =
            Duration::try_from_secs_f64(refresh.as_secs_f64() * speed).unwrap_or(Duration::MAX);
        let mut due = None;
        while let Some(Rendered { frame, .. }) = &self.next {
            let pts = frame.pts.as_micros();
            let is_due = if one_picture {
                due.is_none() && pts <= target
            } else {
                let period = i64::try_from(frame.duration.as_micros()).unwrap_or(i64::MAX);
                videox_core::frame_due(pts, target, period, refresh, due.is_some())
            };
            if !is_due {
                break;
            }
            let next = self.take_next();
            if std::mem::replace(&mut due, next).is_some() {
                self.stats.dropped += 1;
            }
        }
        due
    }

    /// Whether all audio of this generation has played at media time `time`.
    fn audio_over(&self, now: Instant, time: i64) -> bool {
        match self.audio_end {
            Some(end) => time >= end,
            // A stuck device must not keep playback from ending.
            None => now.duration_since(self.audio_alive) > AUDIO_RETRY,
        }
    }

    /// Record when a frame first reached the display. Omit this call if the host lacks feedback.
    pub fn report_presented(&mut self, feedback: Feedback) {
        if let Some((error, skew)) = self.predictor.feedback(feedback) {
            self.stats.prediction_error_us = Some(error);
            self.stats.media_skew_us = Some(skew);
            self.stats.feedback_count += 1;
        }
    }

    /// Return the next redraw time. Worker wakeups can request an earlier redraw.
    #[must_use]
    pub fn next_deadline(&self, timing: PresentationTiming) -> Option<Instant> {
        if !self.state.advancing() {
            return None;
        }
        let now = Instant::now();
        let due = match &self.next {
            Some(next) => next.frame.pts.as_micros(),
            // Only the end is left to report.
            None if self.state.exhausted() => {
                self.shown.end.max(self.audio_end.unwrap_or(i64::MAX))
            }
            None => self.shown.end,
        };
        let predicted = self.predictor.predict(now, timing);
        let (media, speed) = self
            .sound
            .clock(predicted)
            .unwrap_or_else(|| (self.clock.monotonic(predicted), self.clock.speed));
        let remaining = due.saturating_sub(media).max(0) as f64;
        // Use the faster of current speaker speed and newly requested speed so
        // we never oversleep across a pending speed transition.
        let wait = (remaining / speed.max(self.clock.speed)).clamp(1_000.0, 100_000.0);
        Some(now + Duration::from_micros(wait as u64))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.sound.generation.fetch_add(1, Ordering::SeqCst);
        self.interrupt.set(true);
        self.cancel = None;
        self.jobs = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
