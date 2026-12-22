//! Video playback for applications that own their render loop.
//!
//! Open a file or URL with [`Player::open`] for CPU RGBA frames, or use
//! [`Player::builder`] to pass a native GPU device, HTTP headers, or a wake
//! callback. Call [`Player::prepare_frame`] on redraw. Use [`thumbnail`] for
//! seek previews that leave the playhead in place.
//!
//! ```no_run
//! use std::path::Path;
//! use videox::{Event, Player};
//!
//! let mut player = Player::builder(Path::new("movie.mkv")).audio(false).open()?;
//! player.play();
//! // On each redraw, keep the previous image if no new frame is due.
//! if let Some((_id, frame)) = player.prepare_frame(Default::default()) {
//!     println!("{}x{} at {} µs", frame.width, frame.height, frame.pts);
//! }
//! while let Some(event) = player.event() {
//!     if let Event::Error(error) = event {
//!         anyhow::bail!(error);
//!     }
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! Track IDs are typed by kind, so an audio ID cannot select video.
//!
//! ```compile_fail
//! # fn f(player: &mut videox::Player) {
//! let audio = videox::AudioTrackId::from_index(1);
//! player.select_video(audio);
//! # }
//! ```
//!
//! ```compile_fail
//! use videox::{Selection, SubtitleTrackId, VideoTrackId};
//! let _ = Selection {
//!     video: VideoTrackId::from_index(0),
//!     audio: Some(SubtitleTrackId::from_index(1)),
//!     subtitle: None,
//! };
//! ```
//!
//! Statistics, events, and subtitle styles can grow, so they cannot be built or matched exhaustively.
//!
//! ```compile_fail
//! let _ = videox::PlaybackStats { frames: 0, ..Default::default() };
//! ```
//!
//! ```compile_fail
//! let _ = videox::SubtitleStyle { scale: 1.0, ..Default::default() };
//! ```
//!
//! ```compile_fail
//! fn describe(event: videox::Event) -> &'static str {
//!     match event {
//!         videox::Event::Warning(_) => "warning",
//!         videox::Event::Error(_) => "error",
//!         videox::Event::Ended => "ended",
//!         videox::Event::DecodePath(_) => "path",
//!         videox::Event::QualityChanged(_) => "quality",
//!     }
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use videox_native::{DecoderKind, Kind, MediaInfo, Source, SourceColor, Track};
pub use videox_native::{Device, Frame as FrameLease, GpuFrame, Pixels};
pub use videox_native::{
    SubtitleAlign, SubtitleBounds, SubtitleColor, SubtitleEdge, SubtitlePosition, SubtitleStyle,
};

mod audio;
mod error;
mod location;
mod state;
pub mod thumbnail;
mod time;
mod track;
mod worker;
pub use error::{Error, MediaError, PlaybackError};
pub use location::{Headers, Location};
pub use time::{SubtitleDelay, Timestamp};
pub use track::{AudioTrackId, MediaInfoExt, Selection, SubtitleTrackId, TrackId, VideoTrackId};

// The worker shares this module's imports, including anyhow's Result.
use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender, bounded};
use state::{Clock, Finish, Resume, State};
use std::{
    collections::VecDeque,
    fmt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use videox_core::{Adaptive, Predictor, delta};
pub use videox_core::{Feedback, PresentationTiming};
use worker::{Job, JobSender, Message, Start};

/// Native stream indices for the worker. `-1` disables audio or subtitles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tracks {
    pub video: i32,
    pub audio: i32,
    pub subtitle: i32,
}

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

/// An adaptive streaming rendition, such as an HLS variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Variant {
    /// The video stream carrying this rendition.
    pub track: VideoTrackId,
    /// Advertised bitrate in bits per second.
    pub bitrate: u64,
}

/// Where decoding and color conversion ran for the latest frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DecodePath {
    /// Hardware decode, converted on the GPU.
    Hardware,
    /// Software decode, uploaded and converted on the GPU.
    SoftwareGpu,
    /// Hardware decode, downloaded for CPU conversion.
    HardwareDownload,
    /// Software decode and CPU conversion.
    Software,
}

/// Asynchronous notifications. Drain with [`Player::event`] after each poll.
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// A recoverable problem, such as a skipped corrupt packet.
    Warning(String),
    /// Playback stopped because of a fatal failure. The failed pipeline stays
    /// paused, and [`Player::play`] and [`Player::step_forward`] do nothing
    /// until a new pipeline starts, such as after a seek or reopening the player.
    Error(PlaybackError),
    /// The last frame was presented.
    Ended,
    /// The decode path changed.
    DecodePath(DecodePath),
    /// The selected adaptive variant changed.
    QualityChanged(VideoTrackId),
}

/// Cumulative playback counters, reset when the player is created.
#[derive(Default, Debug, Clone)]
#[non_exhaustive]
pub struct PlaybackStats {
    /// Decoder used for the latest frame.
    pub decoder: Option<DecoderKind>,
    /// Whether the last poll used an audio device clock.
    pub audio_clock: bool,
    /// Number of delivered frames selected while the audio clock was valid.
    pub audio_clock_frames: u64,
    /// Frames returned by [`Player::prepare_frame`].
    pub frames: u64,
    /// Frames decoded but never presented.
    pub dropped: u64,
    /// Subset of dropped frames skipped before color conversion and composition.
    pub skipped_before_render: u64,
    /// Frames converted and waiting for presentation.
    pub queued: usize,
    /// Total GPU conversion time.
    pub gpu_pass_ns: u64,
    /// Total subtitle mask bytes uploaded.
    pub mask_bytes: u64,
    /// Total bytes uploaded to the GPU.
    pub upload_bytes: u64,
    /// Total bytes downloaded from the GPU.
    pub download_bytes: u64,
    /// Decode path of the latest frame.
    pub path: Option<DecodePath>,
    /// Number of [`Player::report_presented`] calls matched to a frame.
    pub feedback_count: u64,
    /// Latest refresh prediction error in microseconds.
    pub prediction_error_us: Option<i64>,
    /// Latest media time skew at presentation in microseconds.
    pub media_skew_us: Option<i64>,
}

type Wake = Arc<dyn Fn() + Send + Sync>;

struct Config {
    device: Option<Arc<Device>>,
    hdr: bool,
    audio: bool,
    wake: Wake,
    headers: Headers,
    subtitle_style: Option<SubtitleStyle>,
}

/// Configures and opens a [`Player`]. Create with [`Player::builder`].
///
/// ```no_run
/// use videox::{Headers, Player};
///
/// let headers = Headers::new().with("Authorization", "Bearer token")?;
/// let player = Player::builder("https://example.com/master.m3u8")
///     .headers(headers)
///     .audio(false)
///     .wake(|| { /* request a redraw */ })
///     .open()?;
/// # Ok::<(), videox::Error>(())
/// ```
#[must_use = "call `open` to create the player"]
pub struct PlayerBuilder {
    location: Location,
    config: Config,
}

impl PlayerBuilder {
    /// Produce GPU frames on this native device. `None` (the default) produces RGBA8 frames.
    pub fn device(mut self, device: impl Into<Option<Arc<Device>>>) -> Self {
        self.config.device = device.into();
        self
    }
    /// Request BT.2100 PQ HDR GPU output (`RGBA16F`) when the device and source
    /// support it. Software RGBA fallbacks remain SDR. Defaults to `false`.
    pub fn hdr(mut self, hdr: bool) -> Self {
        self.config.hdr = hdr;
        self
    }
    /// Select the first audio track and open the default audio output on startup.
    /// Passing `false` skips initial audio selection and output creation. Calling
    /// [`Player::select_audio`] with `Some(id)` or [`Player::select`] with an
    /// audio track later lets the player open audio output asynchronously during
    /// playback. Defaults to `true`.
    pub fn audio(mut self, audio: bool) -> Self {
        self.config.audio = audio;
        self
    }
    /// Called from worker threads when a new frame or event is ready. Request a redraw and return.
    pub fn wake(mut self, wake: impl Fn() + Send + Sync + 'static) -> Self {
        self.config.wake = Arc::new(wake);
        self
    }
    /// Extra HTTP(S) request headers, also sent for HLS playlists and segments.
    pub fn headers(mut self, headers: Headers) -> Self {
        self.config.headers = headers;
        self
    }
    /// Viewer style overrides for plain text subtitles (SRT, WebVTT and
    /// similar), applied from the first decoded frame. `None` (the default)
    /// keeps each track's own style.
    pub fn subtitle_style(mut self, style: impl Into<Option<SubtitleStyle>>) -> Self {
        self.config.subtitle_style = style.into();
        self
    }
    /// Probe the source synchronously and start the paused playback workers.
    /// Call on a loader thread for network sources. Decoding, seeking and
    /// subsequent reads are asynchronous. Call [`Player::play`] to advance.
    pub fn open(self) -> Result<Player, Error> {
        Player::start(self.location, self.config)
    }
}

impl fmt::Debug for PlayerBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlayerBuilder")
            .field("location", &self.location)
            .field("device", &self.config.device.is_some())
            .field("hdr", &self.config.hdr)
            .field("audio", &self.config.audio)
            .field("headers", &self.config.headers)
            .field("subtitle_style", &self.config.subtitle_style)
            .finish_non_exhaustive()
    }
}

/// A paused-by-default video player. Poll it from the render thread.
pub struct Player {
    location: Location,
    info: MediaInfo,
    interrupt: videox_native::Interrupt,
    selection: Selection,
    options: Config,
    quality: Quality,
    control: Arc<worker::Control>,
    drain: Arc<AtomicI32>,
    external: Option<String>,
    sound: Arc<audio::Sound>,
    sink: Option<audio::Sink>,
    reopening: Option<Receiver<Result<audio::Sink>>>,
    retry_audio: Instant,
    cancel: Option<Sender<()>>,
    rx: Receiver<FrameLease>,
    messages: Receiver<Message>,
    events: VecDeque<Event>,
    clock: Clock,
    state: State,
    next: Option<FrameLease>,
    predictor: Predictor,
    stats: PlaybackStats,
    last_pts: i64,
    last_duration: i64,
    last_end: i64,
    jobs: Option<JobSender>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player")
            .field("location", &self.location)
            .field("selection", &self.selection)
            .field("quality", &self.quality)
            .field("playing", &self.playing())
            .field("ended", &self.ended())
            .field("position", &self.position())
            .finish_non_exhaustive()
    }
}

impl Player {
    /// Open a file or URL with CPU RGBA frames and default audio playback.
    /// Equivalent to `Player::builder(location).open()`.
    pub fn open(location: impl Into<Location>) -> Result<Self, Error> {
        Self::builder(location).open()
    }
    /// Configure a player for a file or URL.
    pub fn builder(location: impl Into<Location>) -> PlayerBuilder {
        PlayerBuilder {
            location: location.into(),
            config: Config {
                device: None,
                hdr: false,
                audio: true,
                wake: Arc::new(|| {}),
                headers: Headers::new(),
                subtitle_style: None,
            },
        }
    }
    fn start(location: Location, options: Config) -> Result<Self, Error> {
        let url = location.to_ffmpeg()?;
        let source = Source::open_with_headers(&url, options.headers.to_ffmpeg().as_deref())
            .map_err(Error::open)?;
        let interrupt = source.interrupt();
        let info = source.info();
        let selection = Selection {
            video: info.first_of().ok_or(Error::NoVideo)?,
            audio: if options.audio { info.first_of() } else { None },
            subtitle: info.first_of(),
        };
        let sound = Arc::<audio::Sound>::default();
        let mut events = VecDeque::new();
        let sink = if selection.audio.is_some() {
            match audio::Sink::open(sound.clone()) {
                Ok(s) => Some(s),
                Err(e) => {
                    events.push_back(Event::Warning(format!("silent playback: {e}")));
                    None
                }
            }
        } else {
            None
        };
        let (jobs, worker) = worker::start(source)?;
        let control = Arc::new(worker::Control::with_style(options.subtitle_style.clone()));
        let mut p = Self {
            location,
            info,
            interrupt,
            selection,
            options,
            quality: Quality::Auto,
            control,
            drain: Arc::new(AtomicI32::new(-1)),
            external: None,
            sound,
            sink,
            reopening: None,
            retry_audio: Instant::now() + Duration::from_secs(2),
            cancel: None,
            rx: bounded(1).1,
            messages: bounded(1).1,
            events,
            clock: Clock::new(Instant::now()),
            state: State::default(),
            next: None,
            predictor: Predictor::default(),
            stats: PlaybackStats::default(),
            last_pts: 0,
            last_duration: 40_000,
            last_end: 0,
            jobs: Some(jobs),
            worker: Some(worker),
        };
        p.restart(0, Start::Open);
        Ok(p)
    }
    fn push_event(&mut self, event: Event) {
        const MAX_EVENTS: usize = 256;
        if self.events.len() >= MAX_EVENTS {
            // Prefer to retain terminal events when a host falls behind.
            let index = self
                .events
                .iter()
                .position(|event| !matches!(event, Event::Error(_) | Event::Ended))
                .unwrap_or(0);
            self.events.remove(index);
        }
        self.events.push_back(event);
    }
    fn restart(&mut self, target: i64, start: Start) {
        self.drain = Arc::new(AtomicI32::new(-1));
        self.control.playhead.store(i64::MIN, Ordering::Release);
        // SeqCst pairs with the audio callback's offset check.
        self.sound.playing.store(false, Ordering::SeqCst);
        let generation = self.sound.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Interrupting a read on a non-seekable transport can permanently
        // close the only connection. Let that read finish during replacement.
        if start == Start::Seek {
            self.interrupt.set(true);
        }
        self.cancel.take();
        self.sound.invalidate_clock();
        self.next = None;
        self.state.restart();
        self.last_pts = target;
        self.last_end = target;
        self.clock.set(Instant::now(), target);
        self.predictor = Predictor::default();
        let (cancel, stop) = bounded(0);
        self.cancel = Some(cancel);
        let (frames, rx) = bounded(4);
        self.rx = rx;
        let (events, msg) = bounded(16);
        self.messages = msg;
        let job = Job {
            generation,
            target,
            start,
            tracks: self.selection.raw(),
            device: self.options.device.clone(),
            audio: self
                .sink
                .as_ref()
                .map(|s| (s.rate, s.channels, s.tx.clone())),
            hdr: self.options.hdr,
            control: self.control.clone(),
            drain: self.drain.clone(),
            external: self.external.clone(),
            frames,
            events,
            cancel: stop,
            wake: self.options.wake.clone(),
            sound: self.sound.clone(),
            variants: self.raw_variants(),
            live: !self.info.seekable,
        };
        if self.jobs.as_ref().unwrap().send(job).is_err() {
            self.fail(PlaybackError::WorkerStopped);
        }
    }
    fn fail(&mut self, error: PlaybackError) {
        self.pause();
        self.interrupt.set(true);
        // Only a new generation can supply frames again. Disconnect both
        // queues so a late frame cannot re-anchor the clock after failure.
        self.cancel.take();
        self.next = None;
        self.rx = crossbeam_channel::never();
        self.messages = crossbeam_channel::never();
        self.stats.queued = 0;
        self.push_event(Event::Error(error));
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
        self.info
            .duration
            .and_then(|d| u64::try_from(d).ok())
            .map(Duration::from_micros)
    }
    /// Whether [`seek`](Self::seek), [`chapter`](Self::chapter) and
    /// [`step_backward`](Self::step_backward) are available.
    #[must_use]
    pub fn is_seekable(&self) -> bool {
        self.info.seekable
    }
    /// The decoded streams.
    #[must_use]
    pub fn selection(&self) -> Selection {
        self.selection
    }

    /// Configure an independent, lazy thumbnail decoder with the current
    /// location, video selection, HTTP headers and native device.
    pub fn thumbnails(&self) -> thumbnail::ThumbnailBuilder {
        let builder = thumbnail::ThumbnailDecoder::builder(self.location.clone())
            .video(self.selection.video)
            .headers(self.options.headers.clone());
        match &self.options.device {
            Some(device) => builder.device(device.clone()),
            None => builder,
        }
    }
    /// Create an independent, lazy thumbnail decoder using the current video
    /// selection, HTTP headers and native device. Recreate it after switching
    /// sources, tracks or devices to pick up the new settings.
    #[must_use]
    pub fn thumbnail_decoder(&self) -> thumbnail::ThumbnailDecoder {
        self.thumbnails().build()
    }
    /// Cumulative playback counters.
    #[must_use]
    pub fn stats(&self) -> &PlaybackStats {
        &self.stats
    }
    /// Take the oldest pending event.
    pub fn event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }
    /// Whether playback is running, including while waiting for the first frame.
    #[must_use]
    pub fn playing(&self) -> bool {
        self.state.running()
    }
    /// Whether the last frame was presented. On seekable sources, [`play`](Self::play) rewinds.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.state.ended()
    }
    /// Start or resume playback, cancelling any pending [`step_forward`](Self::step_forward).
    /// After the end, restarts from the beginning on seekable sources while
    /// non-seekable sources stay ended. After an [`Event::Error`], does nothing
    /// until a new pipeline starts (such as after a seek or reopening).
    pub fn play(&mut self) {
        if self.cancel.is_none() {
            return;
        }
        let Some(resume) = self.state.resume(self.info.seekable) else {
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
                .store(self.state.ready(), Ordering::Release)
        }
    }
    /// Pause playback, keeping the current frame.
    pub fn pause(&mut self) {
        let now = Instant::now();
        self.clock.set(now, self.time(now));
        self.state.pause();
        self.sound.playing.store(false, Ordering::SeqCst);
        self.sound.invalidate_clock();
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
            self.sound
                .speed
                .store((speed as f32).to_bits(), Ordering::Release);
        }
    }
    /// Pause if playing and advance by one decoded video frame. Calling
    /// [`play`](Self::play) or restarting playback cancels a pending step. After
    /// an [`Event::Error`], does nothing until a new pipeline starts.
    pub fn step_forward(&mut self) {
        if self.state.running() && !self.state.ended() {
            self.pause();
        }
        if self.cancel.is_some() {
            self.state.step();
        }
    }
    /// Pause if playing and step back by one video frame duration.
    pub fn step_backward(&mut self) -> Result<(), Error> {
        self.ensure_seekable()?;
        if self.state.running() {
            self.pause();
        }
        let current = self.last_pts.min(self.clock.position().max(0));
        let frame_us = self.last_duration.clamp(16_000, 100_000);
        let target = current.saturating_sub(frame_us + 2_000).max(0);
        self.restart(target, Start::Seek);
        Ok(())
    }
    /// Output volume in `0.0..=1.0`.
    #[must_use]
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.sound.volume.load(Ordering::Relaxed))
    }
    /// Clamp finite volumes to `0.0..=1.0`. Ignore nonfinite values.
    pub fn set_volume(&self, v: f32) {
        if v.is_finite() {
            self.sound
                .volume
                .store(v.clamp(0., 1.).to_bits(), Ordering::Relaxed)
        }
    }
    fn ensure_seekable(&self) -> Result<(), Error> {
        if self.info.seekable {
            Ok(())
        } else {
            Err(Error::NotSeekable)
        }
    }
    /// Seek to a position, clamped to the source's duration. Accepts a
    /// [`Timestamp`] or a [`Duration`] from the origin.
    pub fn seek(&mut self, position: impl Into<Timestamp>) -> Result<(), Error> {
        self.ensure_seekable()?;
        let mut target = position.into().as_micros().max(0);
        if let Some(duration) = self.info.duration.filter(|d| *d >= 0) {
            target = target.min(duration);
        }
        self.restart(target, Start::Seek);
        Ok(())
    }
    /// Seek to the start of a chapter in [`MediaInfo::chapters`].
    pub fn chapter(&mut self, index: usize) -> Result<(), Error> {
        let chapter = self
            .info
            .chapters
            .get(index)
            .ok_or(Error::UnknownChapter(index))?;
        self.seek(Timestamp::from_micros(chapter.start.max(0)))
    }
    /// Change the decoded streams while keeping the playhead. Fails without side
    /// effects if any track is unknown. Selecting an audio track after opening
    /// with `audio(false)` lets the player open audio output asynchronously
    /// during playback.
    pub fn select(&mut self, selection: Selection) -> Result<(), Error> {
        selection.validate(&self.info)?;
        let target = self.time(Instant::now());
        if self.selection.subtitle != selection.subtitle {
            self.external = None;
        }
        if selection != self.selection {
            if self.selection.audio.is_none() && selection.audio.is_some() {
                self.retry_audio = Instant::now();
            }
            self.selection = selection;
            self.reconfigure(target);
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
    /// Switch the audio track, or disable audio with `None`. Passing `Some(id)`
    /// after opening with `audio(false)` lets the player open audio output
    /// asynchronously during playback.
    pub fn select_audio(&mut self, audio: Option<AudioTrackId>) -> Result<(), Error> {
        self.select(self.selection.with_audio(audio))
    }
    /// Switch embedded subtitle track, or disable embedded subtitles with `None`.
    pub fn select_subtitle(&mut self, subtitle: Option<SubtitleTrackId>) -> Result<(), Error> {
        self.select(self.selection.with_subtitle(subtitle))
    }
    fn reconfigure(&mut self, target: i64) {
        if self.info.seekable {
            self.restart(target, Start::Seek);
        } else {
            // Finish already queued live frames before replacing the decoders.
            self.drain
                .store(self.selection.video.raw(), Ordering::Release);
        }
    }
    /// Render subtitles from a local file (for example ASS or SRT, up to
    /// 32 MiB) instead of the embedded track, which is deselected. Selecting
    /// any embedded subtitle track afterwards drops the file. Loading errors
    /// arrive as an [`Event::Warning`].
    pub fn set_external_subtitles(&mut self, path: impl AsRef<Path>) -> Result<(), Error> {
        let path = path.as_ref();
        let path = path
            .to_str()
            .ok_or_else(|| Error::InvalidPath(path.to_owned()))?;
        // External subtitles replace the embedded track, so selecting any
        // embedded track afterwards counts as a change and drops the file.
        self.selection.subtitle = None;
        self.external = Some(path.to_owned());
        self.reconfigure(self.time(Instant::now()));
        Ok(())
    }
    /// Stop rendering the external subtitle file, if any.
    pub fn clear_external_subtitles(&mut self) {
        if self.external.take().is_some() {
            self.reconfigure(self.time(Instant::now()));
        }
    }
    /// The external subtitle file being rendered.
    #[must_use]
    pub fn external_subtitles(&self) -> Option<&Path> {
        self.external.as_deref().map(Path::new)
    }
    /// Applies to subsequent renders, leaving queued frames and the demuxer intact.
    pub fn set_subtitle_delay(&mut self, delay: impl Into<SubtitleDelay>) {
        self.control
            .delay
            .store(delay.into().as_micros(), Ordering::Release);
    }
    /// Restyle plain text subtitles (SRT, WebVTT and similar) on subsequent
    /// renders, or restore each track's own style with `None`. ASS and SSA
    /// tracks keep their author's styles, and picture subtitles are unchanged.
    /// Like [`set_subtitle_delay`](Self::set_subtitle_delay), this leaves
    /// queued frames and the demuxer intact.
    pub fn set_subtitle_style(&mut self, style: Option<SubtitleStyle>) {
        *self
            .control
            .style
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = style;
        self.control.style_version.fetch_add(1, Ordering::AcqRel);
    }
    /// The text subtitle style configured on the builder or via
    /// [`set_subtitle_style`](Self::set_subtitle_style).
    #[must_use]
    pub fn subtitle_style(&self) -> Option<SubtitleStyle> {
        self.control
            .style
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    /// Current subtitle offset.
    #[must_use]
    pub fn subtitle_delay(&self) -> SubtitleDelay {
        SubtitleDelay::from_micros(self.control.delay.load(Ordering::Acquire))
    }
    /// Set the physical size of the coded video content box in `1..=16384`.
    /// The host applies [`Track::rotation`] and aspect ratio during display.
    /// Passing `None` restores source resolution on subsequent renders.
    pub fn set_output_size(&self, size: Option<(u32, u32)>) -> Result<(), Error> {
        let packed = if let Some((w, h)) = size {
            Error::size(w, h)?;
            ((w as u64) << 32) | h as u64
        } else {
            0
        };
        self.control.size.store(packed, Ordering::Release);
        Ok(())
    }
    /// The output size set with [`set_output_size`](Self::set_output_size).
    #[must_use]
    pub fn output_size(&self) -> Option<(u32, u32)> {
        let size = self.control.size.load(Ordering::Acquire);
        (size != 0).then_some(((size >> 32) as u32, size as u32))
    }
    /// Replace a lost device immediately. On non-seekable inputs, replay
    /// compressed packets from a recent keyframe when available.
    pub fn set_output(&mut self, device: Option<Arc<Device>>, hdr: bool) {
        let same_device = match (&self.options.device, &device) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if same_device && self.options.hdr == hdr {
            return;
        }
        self.options.device = device;
        self.options.hdr = hdr;
        let target = self.time(Instant::now());
        if self.info.seekable {
            self.restart(target, Start::Seek);
        } else {
            // A predicted refresh may have selected a frame ahead of the clock.
            let resume = if self.state.advancing() {
                target.max(self.last_end)
            } else {
                target
            };
            self.restart(resume, Start::Replay);
        }
    }
    /// Adaptive streaming renditions for video tracks with an advertised bitrate.
    #[must_use]
    pub fn variants(&self) -> Vec<Variant> {
        self.raw_variants()
            .into_iter()
            .filter_map(|(id, bitrate)| {
                Some(Variant {
                    track: VideoTrackId::from_raw(id)?,
                    bitrate: u64::try_from(bitrate).ok()?,
                })
            })
            .collect()
    }
    fn raw_variants(&self) -> Vec<(i32, i64)> {
        self.info
            .tracks
            .iter()
            .filter(|t| t.kind == Kind::Video && t.bitrate > 0)
            .map(|t| (t.id, t.bitrate))
            .collect()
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
        let rate = self
            .info
            .track(video)
            .filter(|t| t.bitrate > 0)
            .ok_or(Error::UnknownVariant(video))?
            .bitrate;
        if video != self.selection.video {
            let mut s = self.selection;
            s.video = video;
            if s.audio.is_some()
                && let Some(a) = self
                    .info
                    .tracks
                    .iter()
                    .find(|t| t.kind == Kind::Audio && t.bitrate == rate)
                    .and_then(|t| AudioTrackId::from_raw(t.id))
            {
                s.audio = Some(a)
            }
            self.select(s)?;
            self.push_event(Event::QualityChanged(video));
        }
        Ok(())
    }
    fn time(&self, t: Instant) -> i64 {
        if !self.state.advancing() {
            return self.clock.position();
        }
        self.sound
            .time(t)
            .map_or_else(|| self.clock.monotonic(t), |pts| pts.max(0))
    }
    /// The playhead. Never before the origin.
    #[must_use]
    pub fn position(&self) -> Timestamp {
        Timestamp::from_micros(self.time(Instant::now()).max(0))
    }
    // Let video continue on the monotonic clock while a failed audio
    // output is replaced. Opening a default device can block for seconds.
    fn recover_output(&mut self) {
        if self.state.ended() {
            return;
        }
        if self.sink.is_some() && self.sound.failed.load(Ordering::Acquire) {
            self.sink.take();
            self.sound.invalidate_clock();
            self.push_event(Event::Warning(
                "audio output lost, retrying default device".into(),
            ));
            self.retry_audio = Instant::now();
        }
        if let Some(rx) = &self.reopening {
            match rx.try_recv() {
                Ok(Ok(sink)) => {
                    self.sink = Some(sink);
                    if self.selection.audio.is_some() {
                        self.reconfigure(self.time(Instant::now()));
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => return,
                _ => self.retry_audio = Instant::now() + Duration::from_secs(2),
            }
            self.reopening = None;
        }
        if self.sink.is_none()
            && self.selection.audio.is_some()
            && self.state.running()
            && Instant::now() >= self.retry_audio
        {
            let sound = self.sound.clone();
            sound.failed.store(false, Ordering::Release);
            let wake = self.options.wake.clone();
            let (tx, rx) = bounded(1);
            if std::thread::Builder::new()
                .name("video-audio-open".into())
                .spawn(move || {
                    if tx.send(audio::Sink::open(sound)).is_ok() {
                        wake();
                    }
                })
                .is_ok()
            {
                self.reopening = Some(rx);
            } else {
                self.retry_audio = Instant::now() + Duration::from_secs(2);
            }
        }
    }
    /// Poll on the render thread, process worker messages, and return the frame
    /// due at the predicted refresh. Keep showing the previous image on `None`
    /// and drain [`Self::event`] after each call. Associate the returned frame
    /// ID with the surface commit for [`Self::report_presented`]. Frames use
    /// coded orientation so the host applies [`Track::rotation`] and
    /// [`Track::display_aspect`].
    pub fn prepare_frame(&mut self, timing: PresentationTiming) -> Option<(u64, FrameLease)> {
        self.cancel.as_ref()?;
        self.recover_output();
        let skipped = self.control.skipped.swap(0, Ordering::AcqRel);
        self.stats.skipped_before_render += skipped;
        self.stats.dropped += skipped;
        while let Ok(m) = self.messages.try_recv() {
            match m {
                Message::Warning(s) => self.push_event(Event::Warning(s)),
                Message::RetrySoftware(s) => {
                    self.push_event(Event::Warning(format!("{s}, retrying software")));
                    self.set_output(None, false);
                    return None;
                }
                Message::Error(s) => {
                    self.fail(s);
                    return None;
                }
                Message::Variant(id) => {
                    if let Some(id) = VideoTrackId::from_raw(id)
                        && self.state.running()
                        && self.quality == Quality::Auto
                        && self.drain.load(Ordering::Acquire) < 0
                    {
                        let _ = self.switch(id);
                    }
                }
                Message::End => self.state.end_of_input(),
            }
        }
        let now = Instant::now();
        if self.next.is_none() {
            self.next = self.rx.try_recv().ok()
        }
        let starting = !self.state.ready();
        if starting
            && let Some(first) = &self.next
            && self.state.first_frame()
        {
            self.clock.set(now, first.pts.max(0));
            self.sound
                .playing
                .store(self.state.running(), Ordering::Release);
        }
        let audio = self.sound.clock(now);
        self.stats.audio_clock = audio.is_some();
        if self.state.advancing()
            && let Some((audio_pts, _)) = audio
        {
            self.clock.set(now, audio_pts)
        }
        let predicted = self.predictor.predict(now, timing);
        let (target, active_speed) = if !self.state.advancing() {
            (self.clock.position(), self.clock.speed)
        } else if let Some((pts, sp)) = self.sound.clock(predicted) {
            (pts.max(0), sp)
        } else {
            (self.clock.monotonic(predicted), self.clock.speed)
        };
        if self.state.advancing() {
            let playhead = audio.map_or_else(|| self.clock.monotonic(now), |(pts, _)| pts.max(0));
            self.control.playhead.store(playhead, Ordering::Release);
        }
        let mut due = None;
        let running = self.state.running();
        if self.state.step_pending()
            && !starting
            && let Some(next) = self.next.take()
        {
            self.state.stepped();
            self.clock.set(now, next.pts.max(0));
            due = Some(next);
            self.next = self.rx.try_recv().ok();
        } else {
            let scaled_refresh =
                Duration::try_from_secs_f64(timing.refresh.as_secs_f64() * active_speed)
                    .unwrap_or(Duration::MAX);
            while self.next.as_ref().is_some_and(|f| {
                if starting || !running {
                    return due.is_none() && f.pts <= target;
                }
                videox_core::frame_due(f.pts, target, f.duration, scaled_refresh, due.is_some())
            }) {
                if due.is_some() {
                    self.stats.dropped += 1
                }
                due = self.next.take();
                self.next = self.rx.try_recv().ok();
            }
        }
        self.stats.queued = self.rx.len() + usize::from(self.next.is_some());
        let idle = self.stats.queued == 0 && due.is_none();
        match self.state.finish(
            idle,
            idle && self.time(now) >= self.last_end,
            self.drain.load(Ordering::Acquire) >= 0,
        ) {
            Finish::No => {}
            Finish::Drain => {
                self.restart(self.last_end, Start::Drain);
                return None;
            }
            Finish::End => {
                self.pause();
                self.state.end();
                self.push_event(Event::Ended);
            }
        }
        let f = due?;
        self.last_pts = f.pts.max(0);
        if f.duration > 0 {
            self.last_duration = f.duration;
        }
        self.last_end = f.pts.saturating_add(f.duration.max(1));
        let gpu = matches!(f.pixels, Pixels::Gpu(_));
        let path = match (f.hardware, gpu) {
            (true, true) => DecodePath::Hardware,
            (true, false) => DecodePath::HardwareDownload,
            (false, true) => DecodePath::SoftwareGpu,
            (false, false) => DecodePath::Software,
        };
        if self.stats.path != Some(path) {
            self.push_event(Event::DecodePath(path));
            self.stats.path = Some(path)
        }
        self.stats.decoder = Some(f.decoder);
        self.stats.frames += 1;
        self.stats.audio_clock_frames += u64::from(self.stats.audio_clock);
        self.stats.gpu_pass_ns += f.pass_ns;
        self.stats.mask_bytes += f.mask_bytes;
        self.stats.upload_bytes += f.upload_bytes;
        self.stats.download_bytes += f.download_bytes;
        let id = self.stats.frames;
        self.predictor
            .record(id, now, predicted, target.saturating_sub(f.pts));
        Some((id, f))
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
        let pts = self.next.as_ref().map(|f| f.pts).unwrap_or(self.last_end);
        let predicted = self.predictor.predict(now, timing);
        let (media, active_speed) = self
            .sound
            .clock(predicted)
            .unwrap_or_else(|| (self.clock.monotonic(predicted), self.clock.speed));
        let remaining = pts.saturating_sub(media).max(0) as f64;
        // Use the faster of current speaker speed and newly requested speed so
        // we never oversleep across a pending speed transition.
        let rate = active_speed.max(self.clock.speed);
        let wait_us = (remaining / rate).clamp(1000.0, 100_000.0) as u64;
        Some(now + Duration::from_micros(wait_us))
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.sound.generation.fetch_add(1, Ordering::SeqCst);
        self.interrupt.set(true);
        self.cancel.take();
        self.jobs.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "run `cargo xtask fixtures` first"]
    fn fatal_error_freezes_the_clock_until_restart() {
        let mut p = Player::builder("../../fixtures/main10.mkv")
            .audio(false)
            .open()
            .unwrap();
        p.play();
        let (tx, rx) = bounded(1);
        p.messages = rx;
        tx.send(Message::Error(PlaybackError::WorkerStopped))
            .unwrap();
        assert!(p.prepare_frame(Default::default()).is_none());
        assert!(matches!(
            p.event(),
            Some(Event::Error(PlaybackError::WorkerStopped))
        ));
        let stopped = p.position();
        p.play();
        p.step_forward();
        assert!(!p.playing() && !p.ended() && !p.state.step_pending());
        assert_eq!(p.position(), stopped);
        assert!(p.next_deadline(Default::default()).is_none());
        p.seek(Duration::ZERO).unwrap();
        p.play();
        assert!(p.playing());
    }

    #[test]
    #[ignore = "run `cargo xtask fixtures` first"]
    fn audio_can_be_selected_after_opening_silently() {
        let mut p = Player::builder("../../fixtures/main10.mkv")
            .audio(false)
            .open()
            .unwrap();
        assert!(p.selection.audio.is_none());
        let audio = p.info.audio_tracks().next().unwrap().0;
        p.select_audio(Some(audio)).unwrap();
        assert_eq!(p.selection.audio, Some(audio));
        assert!(p.retry_audio <= Instant::now());
    }

    #[test]
    #[ignore = "requires an active audio output and `cargo xtask fixtures`"]
    fn recover_audio_device() {
        if std::env::var_os("VIDEO_TEST_AUDIO").is_none() {
            return;
        }
        let mut p = Player::open("../../fixtures/main10.mkv").unwrap();
        p.set_volume(0.);
        p.play();
        let end = Instant::now() + Duration::from_secs(10);
        let mut failed = false;
        while Instant::now() < end {
            p.prepare_frame(Default::default());
            if !failed && p.stats().audio_clock {
                p.sound.failed.store(true, Ordering::Release);
                failed = true;
            } else if failed
                && p.stats().audio_clock
                && p.sound.generation.load(Ordering::Acquire) > 1
            {
                assert_eq!(p.volume(), 0.);
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no audio clock recovery, failure injected={failed}");
    }
}
