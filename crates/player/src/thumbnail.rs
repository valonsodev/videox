//! Independent, video-only seek previews. Use [`ThumbnailDecoder`] on your own
//! thread for filmstrips or [`ThumbnailWorker`] for coalesced hover requests.
//! Cache completed images or imported textures in the host, scoped to a source
//! and track. Neither API changes the playback position. Every backend bakes
//! stream rotation into the rendered thumbnail pixels.

mod worker;
pub use worker::{Cancellation, RequestId, ThumbnailResult, ThumbnailWorker, Wake};

use crate::{
    Device, Error, FrameLease, Headers, Kind, Location, MediaInfo, Source, Timestamp, Track,
    VideoTrackId, worker::Recovery,
};
use anyhow::{Context, Result, ensure};
use std::{fmt, num::NonZeroU16, sync::Arc};
use wgpu_video_native::{Packet, ThumbnailVideo};

/// How closely a thumbnail must match the requested position.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Precision {
    /// First decodable picture after a backward seek. May be a GOP away.
    #[default]
    Fast,
    /// Last picture at or before the target, or the first if the target precedes it.
    Accurate,
}

/// Output dimensions of a thumbnail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Size {
    /// Largest aspect-preserving image inside these bounds, without padding.
    Fit(u32, u32),
    /// Stretch to exactly these dimensions.
    Exact(u32, u32),
    /// Native pixel dimensions, corrected for sample aspect ratio and rotation.
    Original,
}
impl Default for Size {
    fn default() -> Self {
        Self::Fit(240, 135)
    }
}
impl Size {
    fn validate(self) -> Result<(), Error> {
        match self {
            Self::Fit(w, h) | Self::Exact(w, h) => Error::size(w, h),
            Self::Original => Ok(()),
        }
    }
    fn dimensions(self, track: &Track) -> Result<(u32, u32)> {
        let size = match self {
            Self::Exact(w, h) => (w, h),
            Self::Fit(w, h) => {
                let aspect = track.display_aspect().context("missing video dimensions")?;
                if w as f32 / h as f32 > aspect {
                    ((h as f32 * aspect).round().clamp(1., w as f32) as u32, h)
                } else {
                    (w, (w as f32 / aspect).round().clamp(1., h as f32) as u32)
                }
            }
            Self::Original => {
                let sar = if track.sar_num > 0 && track.sar_den > 0 {
                    track.sar_num as f64 / track.sar_den as f64
                } else {
                    1.
                };
                let w = (track.width as f64 * sar).round() as u32;
                if track.rotation % 180 == 0 {
                    (w, track.height)
                } else {
                    (track.height, w)
                }
            }
        };
        Error::size(size.0, size.1)?;
        Ok(size)
    }
}

/// A thumbnail position, size and precision.
///
/// ```
/// use std::time::Duration;
/// use wgpu_video::thumbnail::{Precision, Size, ThumbnailRequest};
///
/// let request = ThumbnailRequest::at(Duration::from_secs(90))
///     .size(Size::Fit(320, 180))
///     .accurate();
/// assert_eq!(request.precision, Precision::Accurate);
/// ```
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ThumbnailRequest {
    /// Requested presentation time. Times before the origin use the first picture.
    pub position: Timestamp,
    /// Output dimensions. Defaults to fitting inside 240x135.
    pub size: Size,
    /// Defaults to [`Precision::Fast`].
    pub precision: Precision,
}

impl ThumbnailRequest {
    /// A fast request at `position` with the default size.
    #[must_use]
    pub fn at(position: impl Into<Timestamp>) -> Self {
        Self {
            position: position.into(),
            ..Self::default()
        }
    }
    /// Replace the output dimensions.
    #[must_use]
    pub const fn size(self, size: Size) -> Self {
        Self { size, ..self }
    }
    /// Replace the precision.
    #[must_use]
    pub const fn precision(self, precision: Precision) -> Self {
        Self { precision, ..self }
    }
    /// Use [`Precision::Accurate`].
    #[must_use]
    pub const fn accurate(self) -> Self {
        self.precision(Precision::Accurate)
    }

    fn target(self) -> i64 {
        self.position.as_micros().max(0)
    }
}

#[derive(Clone)]
struct InputConfig {
    location: Location,
    device: Option<Arc<Device>>,
    video: Option<VideoTrackId>,
    headers: Headers,
    threads: NonZeroU16,
}

impl fmt::Debug for InputConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Input")
            .field("location", &self.location)
            .field("device", &self.device.is_some())
            .field("video", &self.video)
            .field("headers", &self.headers)
            .field("threads", &self.threads)
            .finish()
    }
}

/// Configures a [`ThumbnailDecoder`]. Create with [`ThumbnailDecoder::builder`]
/// or [`Player::thumbnails`](crate::Player::thumbnails).
///
/// ```no_run
/// use std::{num::NonZeroU16, path::Path};
/// use wgpu_video::thumbnail::{ThumbnailDecoder, ThumbnailRequest};
///
/// let mut previews = ThumbnailDecoder::builder(Path::new("movie.mkv"))
///     .threads(NonZeroU16::MIN)
///     .preview_track(ThumbnailDecoder::builder(Path::new("movie-preview.mkv")))
///     .build();
/// let frame = previews.extract(ThumbnailRequest::at(std::time::Duration::from_secs(5)))?;
/// # Ok::<(), wgpu_video::Error>(())
/// ```
#[derive(Clone, Debug)]
#[must_use = "call `build` to create the decoder"]
pub struct ThumbnailBuilder {
    main: InputConfig,
    preview: Option<InputConfig>,
}

impl ThumbnailBuilder {
    /// Prefer SDR GPU leases on this device. CPU fallback produces packed RGBA8.
    pub fn device(mut self, device: impl Into<Option<Arc<Device>>>) -> Self {
        self.main.device = device.into();
        self
    }
    /// A fixed video stream, independent of a player's adaptive selection.
    /// Defaults to the first video stream.
    pub fn video(mut self, video: impl Into<Option<VideoTrackId>>) -> Self {
        self.main.video = video.into();
        self
    }
    /// Extra HTTP(S) request headers, including for HLS segments.
    pub fn headers(mut self, headers: Headers) -> Self {
        self.main.headers = headers;
        self
    }
    /// Software slice threads. Defaults to four. Use one for a small CPU
    /// budget. Codecs without slice support may decode on a single thread.
    pub fn threads(mut self, threads: NonZeroU16) -> Self {
        self.main.threads = threads;
        self
    }
    /// Route fast requests to an aligned, pregenerated video track. Use the
    /// same location and another video ID for an embedded track. Accurate
    /// requests always use the original input. The preview's headers, device,
    /// and threads are configured independently, and its own preview track is
    /// ignored. Errors return without silently fetching the full-resolution
    /// video.
    pub fn preview_track(mut self, preview: ThumbnailBuilder) -> Self {
        self.preview = Some(preview.main);
        self
    }
    /// Create the decoder. This performs no I/O.
    pub fn build(self) -> ThumbnailDecoder {
        ThumbnailDecoder {
            main: Input::new(self.main),
            preview: self.preview.map(|p| Box::new(Input::new(p))),
            stats: ThumbnailStats::default(),
        }
    }
}

/// Cumulative work performed by a blocking extractor.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct ThumbnailStats {
    /// Demuxer seeks.
    pub seeks: u64,
    /// Pictures decoded.
    pub decoded_frames: u64,
    /// Pictures scaled and rendered.
    pub rendered_frames: u64,
    /// Fast requests served from the held key picture.
    pub reused_keyframes: u64,
}

/// Identity of a seekable key packet and the requested output dimensions.
/// Scope host caches to one source, preview track and device. An individual
/// timestamp may repeat, so the byte offset is part of the identity too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ThumbnailKey {
    /// The decoded video stream.
    pub video: VideoTrackId,
    /// Presentation time of the key packet.
    pub pts: Timestamp,
    /// Byte offset of the key packet.
    pub offset: u64,
    /// Output dimensions.
    pub size: (u32, u32),
}

/// A fast seek has already located the first packet. Drop on a cache hit,
/// or call [`render`](Self::render) to continue without seeking again.
#[must_use = "drop on a cache hit, or call `render`"]
pub struct PreparedThumbnail<'a> {
    input: &'a mut Input,
    stats: &'a mut ThumbnailStats,
    cancel: Option<&'a Cancellation>,
    request: ThumbnailRequest,
    size: (u32, u32),
    first: Option<Packet>,
}

impl PreparedThumbnail<'_> {
    /// Available for fast requests landing directly on a timestamped key
    /// packet with a known offset. Accurate requests always return `None`.
    #[must_use]
    pub fn key(&self) -> Option<ThumbnailKey> {
        let p = self.first.as_ref().filter(|p| p.key)?;
        Some(ThumbnailKey {
            video: VideoTrackId::from_raw(p.stream())?,
            pts: Timestamp::from_micros(p.pts?),
            offset: p.position()?,
            size: self.size,
        })
    }

    /// Return an independently owned frame. A repeated key packet reuses the
    /// held picture even when the caller requests a different output size.
    pub fn render(self) -> Result<FrameLease, Error> {
        let cancel = Cancellation::default();
        let cancel = self.cancel.unwrap_or(&cancel);
        cancel.check()?;
        let key = self.key().map(|k| (k.pts.as_micros(), k.offset));
        let session = self.input.session.as_mut().unwrap();
        let result = session.extract(self.request, self.size, self.first, key, cancel, self.stats);
        result.map_err(|error| {
            self.input.recover(&error);
            if cancel.is_cancelled() {
                Error::Cancelled
            } else {
                Error::from_internal(error)
            }
        })
    }
}

struct Input {
    options: InputConfig,
    session: Option<Session>,
}

impl Input {
    fn new(options: InputConfig) -> Self {
        Self {
            options,
            session: None,
        }
    }

    fn open(&mut self, cancel: &Cancellation) -> Result<&mut Session> {
        if let Some(session) = &self.session {
            cancel.register(session.source.interrupt());
        } else {
            self.session = Some(Session::open(&self.options, cancel)?);
        }
        Ok(self.session.as_mut().unwrap())
    }

    fn recover(&mut self, error: &anyhow::Error) {
        if error
            .downcast_ref::<Error>()
            .is_some_and(Error::is_cancelled)
        {
            // Cancellation between packets leaves the transport usable.
            let session = self.session.as_mut().unwrap();
            session.held = None;
            session.held_key = None;
        } else {
            // An interrupted transport may no longer be usable even after a seek.
            self.session = None;
        }
    }
}

/// Reuses one demuxer and decoder per input. Construction performs no I/O.
pub struct ThumbnailDecoder {
    main: Input,
    preview: Option<Box<Input>>,
    stats: ThumbnailStats,
}

impl fmt::Debug for ThumbnailDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailDecoder")
            .field("main", &self.main.options)
            .field("preview", &self.preview.as_ref().map(|p| &p.options))
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl ThumbnailDecoder {
    /// A decoder with default settings. Equivalent to `builder(location).build()`.
    #[must_use]
    pub fn new(location: impl Into<Location>) -> Self {
        Self::builder(location).build()
    }

    /// Configure a decoder for a file or URL.
    pub fn builder(location: impl Into<Location>) -> ThumbnailBuilder {
        ThumbnailBuilder {
            main: InputConfig {
                location: location.into(),
                device: None,
                video: None,
                headers: Headers::new(),
                threads: NonZeroU16::new(4).unwrap(),
            },
            preview: None,
        }
    }

    /// Synchronously open and probe the original input. This does not decode
    /// a picture or initialize the rendering pipeline.
    pub fn open(&mut self) -> Result<&MediaInfo, Error> {
        match self.main.open(&Cancellation::default()) {
            Ok(session) => Ok(&session.info),
            Err(error) => Err(Error::from_internal(error)),
        }
    }

    /// Cumulative work counters.
    #[must_use]
    pub fn stats(&self) -> ThumbnailStats {
        self.stats
    }

    /// Initialize the fast path, including the first decode, scale and GPU
    /// render, on a loader thread. Use the intended hover size and position.
    /// Use [`extract`](Self::extract) instead to retain the first image.
    pub fn prewarm(&mut self, position: impl Into<Timestamp>, size: Size) -> Result<(), Error> {
        self.extract(ThumbnailRequest::at(position).size(size))
            .map(drop)
    }

    /// Resolve a fast request for a host cache lookup before decoding. This
    /// can perform I/O. Use a loader thread or a custom worker provider.
    pub fn prepare(&mut self, request: ThumbnailRequest) -> Result<PreparedThumbnail<'_>, Error> {
        self.prepare_inner(request, None)
    }

    /// Cancellable form of [`prepare`](Self::prepare) for custom workers.
    pub fn prepare_with_cancel<'a>(
        &'a mut self,
        request: ThumbnailRequest,
        cancel: &'a Cancellation,
    ) -> Result<PreparedThumbnail<'a>, Error> {
        self.prepare_inner(request, Some(cancel))
    }

    fn prepare_inner<'a>(
        &'a mut self,
        request: ThumbnailRequest,
        token: Option<&'a Cancellation>,
    ) -> Result<PreparedThumbnail<'a>, Error> {
        request.size.validate()?;
        let cancel = Cancellation::default();
        let cancel = token.unwrap_or(&cancel);
        cancel.check()?;
        let input = match request.precision {
            Precision::Fast => self.preview.as_deref_mut().unwrap_or(&mut self.main),
            Precision::Accurate => &mut self.main,
        };
        let session = input.open(cancel).map_err(Error::from_internal)?;
        let size = request
            .size
            .dimensions(&session.info.tracks[session.track])
            .map_err(Error::from_internal)?;
        let first = if request.precision == Precision::Fast {
            match session.seek_first(request.target(), cancel, &mut self.stats) {
                Ok(packet) => packet,
                Err(error) => {
                    input.recover(&error);
                    return Err(if cancel.is_cancelled() {
                        Error::Cancelled
                    } else {
                        Error::from_internal(error)
                    });
                }
            }
        } else {
            None
        };
        Ok(PreparedThumbnail {
            input,
            stats: &mut self.stats,
            cancel: token,
            request,
            size,
            first,
        })
    }

    /// Block until a thumbnail is available. The returned PTS is in microseconds
    /// relative to the source origin and can differ from the requested position.
    pub fn extract(&mut self, request: ThumbnailRequest) -> Result<FrameLease, Error> {
        self.prepare(request)?.render()
    }

    /// Use the worker's cancellation token when wrapping this decoder in a
    /// custom provider, for example to encode the image before publication.
    pub fn extract_with_cancel(
        &mut self,
        request: ThumbnailRequest,
        cancel: &Cancellation,
    ) -> Result<FrameLease, Error> {
        self.prepare_with_cancel(request, cancel)?.render()
    }

    /// Move this extractor (including any warmed decoder) onto a dedicated thread.
    pub fn into_worker(mut self, wake: Wake) -> Result<ThumbnailWorker, Error> {
        ThumbnailWorker::with_provider(wake, move |request, cancel| {
            self.extract_with_cancel(request, cancel)
        })
    }
}

struct Session {
    source: Source,
    info: MediaInfo,
    track: usize,
    video: ThumbnailVideo,
    held: Option<i64>,
    held_key: Option<(i64, u64)>,
    next: Option<i64>,
    draining: bool,
}

impl Session {
    fn open(options: &InputConfig, cancel: &Cancellation) -> Result<Self> {
        let url = options.location.to_ffmpeg()?;
        let headers = options.headers.to_ffmpeg();
        let mut source = match Source::open_interruptible(&url, headers.as_deref(), |interrupt| {
            cancel.register(interrupt)
        }) {
            Ok(source) => source,
            Err(error) => {
                cancel.check()?;
                return Err(Error::open(error).into());
            }
        };
        cancel.check()?;
        let info = source.info();
        ensure!(info.seekable, Error::NotSeekable);
        let track = info
            .tracks
            .iter()
            .position(|t| {
                t.kind == Kind::Video
                    && options
                        .video
                        .is_none_or(|id| u32::try_from(t.id).ok() == Some(id.index()))
            })
            .ok_or(match options.video {
                Some(id) => Error::UnknownTrack {
                    kind: Kind::Video,
                    index: id.index(),
                },
                None => Error::NoVideo,
            })?;
        let id = info.tracks[track].id;
        let threads = options.threads.get();
        source.select(id, -1, -1);
        let video = match source.thumbnail_video(id, options.device.clone(), threads) {
            Err(_) if options.device.is_some() => source.thumbnail_video(id, None, threads)?,
            result => result?,
        };
        Ok(Self {
            source,
            info,
            track,
            video,
            held: None,
            held_key: None,
            next: None,
            draining: false,
        })
    }

    fn seek_point(&self, target: i64) -> i64 {
        // A container's reported duration can precede delayed final pictures.
        // Clamp the seek point, not the presentation target.
        self.info
            .duration
            .map_or(target, |d| target.min(d.saturating_sub(1).max(0)))
    }

    fn seek_first(
        &mut self,
        target: i64,
        cancel: &Cancellation,
        stats: &mut ThumbnailStats,
    ) -> Result<Option<Packet>> {
        // Even if the caller drops the prepared request on a cache hit,
        // the demuxer no longer follows any previous accurate lookahead.
        if self.held_key.is_none() {
            self.held = None;
        }
        stats.seeks += 1;
        self.source
            .seek(self.seek_point(target))
            .context("thumbnail seek")?;
        self.read_video(cancel, &mut Recovery::default())
    }

    fn read_video(
        &mut self,
        cancel: &Cancellation,
        errors: &mut Recovery,
    ) -> Result<Option<Packet>> {
        loop {
            cancel.check()?;
            match self.source.read() {
                Ok(Some(p)) if p.stream() != self.info.tracks[self.track].id => continue,
                Ok(packet) => return Ok(packet),
                Err(e) => {
                    errors.reject(e)?;
                }
            }
        }
    }

    /// Receive before feeding another packet, including on entry after a previous
    /// request stopped mid-packet. Send EOF only once and drain delayed B-frames.
    fn advance(
        &mut self,
        cancel: &Cancellation,
        stats: &mut ThumbnailStats,
        mut first: Option<Packet>,
    ) -> Result<()> {
        let fast = first.is_some();
        let mut drain_key = false;
        let mut errors = Recovery::default();
        loop {
            cancel.check()?;
            match self.video.receive() {
                Ok(Some(pts)) => {
                    stats.decoded_frames += 1;
                    self.next = Some(pts);
                    return Ok(());
                }
                Ok(None) if self.draining => return Ok(()),
                Ok(None) => {}
                Err(e) => {
                    errors.reject(e)?;
                    continue;
                }
            }
            // Reordered codecs may ask for several more pictures before
            // exposing a complete keyframe. Drain it now for fast previews.
            if drain_key {
                self.draining = true;
                self.video.send(None)?;
                continue;
            }
            let packet = match first.take() {
                Some(p) => Some(p),
                None => self.read_video(cancel, &mut errors)?,
            };
            self.draining = packet.is_none();
            if let Err(e) = self.video.send(packet.as_ref()) {
                errors.reject(e)?;
            } else {
                drain_key = fast && packet.is_some_and(|p| p.key);
            }
        }
    }

    fn extract(
        &mut self,
        request: ThumbnailRequest,
        size: (u32, u32),
        mut first: Option<Packet>,
        key: Option<(i64, u64)>,
        cancel: &Cancellation,
        stats: &mut ThumbnailStats,
    ) -> Result<FrameLease> {
        let target = request.target();
        let precision = request.precision;
        let reuse = key.is_some() && self.held_key == key;
        // Keep decoding for short forward steps, including requests falling
        // inside the same variable-duration frame. Never reuse a later picture.
        let nearby = precision == Precision::Accurate
            && self.held_key.is_none()
            && !self.draining
            && self.held.is_some_and(|pts| {
                pts <= target
                    && (target.saturating_sub(pts) <= 250_000
                        || self.next.is_some_and(|next| target < next))
            });
        if reuse {
            stats.reused_keyframes += 1;
        } else if !nearby {
            let mut start = self.seek_point(target);
            let mut backoff = 1_000_000i64;
            let mut fast = precision == Precision::Fast;
            loop {
                cancel.check()?;
                self.video.flush();
                self.held = None;
                self.held_key = None;
                self.next = None;
                self.draining = false;
                if !fast {
                    stats.seeks += 1;
                    self.source.seek(start).context("thumbnail seek")?;
                }
                if !fast || first.is_some() {
                    self.advance(cancel, stats, first.take())?;
                }
                if fast && self.next.is_none() {
                    // A key packet was not independently decodable. Retry
                    // with ordinary packet feeding before seeking farther back.
                    fast = false;
                    continue;
                }
                if start == 0
                    || self
                        .next
                        .is_some_and(|pts| precision == Precision::Fast || pts <= target)
                {
                    break;
                }
                // Sparse indexes or a trailing audio-only interval can land
                // after the target. Retry progressively earlier seek points.
                start = start.saturating_sub(backoff).max(0);
                backoff = backoff.saturating_mul(2);
            }
            self.hold_next()?;
            self.held_key = key;
        }
        if precision == Precision::Accurate {
            while self.held.is_some_and(|pts| pts < target) {
                if self.next.is_none() {
                    self.advance(cancel, stats, None)?;
                }
                if self.next.is_none_or(|pts| pts > target) {
                    break;
                }
                self.hold_next()?;
            }
        }
        cancel.check()?;
        let frame = self.video.render(size)?;
        stats.rendered_frames += 1;
        Ok(frame)
    }

    fn hold_next(&mut self) -> Result<()> {
        ensure!(self.next.is_some(), "no decodable thumbnail picture");
        self.video.hold()?;
        self.held = self.next.take();
        Ok(())
    }
}
