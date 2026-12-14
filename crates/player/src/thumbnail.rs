//! Independent, video-only seek previews. Use [`ThumbnailDecoder`] on your own
//! thread for filmstrips or [`ThumbnailWorker`] for coalesced hover requests.
//! Cache completed images or imported textures in the host, scoped to a source
//! and track. Neither API changes the playback position.

mod worker;
pub use worker::{Cancellation, RequestId, ThumbnailResult, ThumbnailWorker, Wake};

use crate::{Device, FrameLease, Kind, MediaInfo, Source, Track, worker::Recovery};
use anyhow::{Context, Result, ensure};
use std::{sync::Arc, time::Duration};
use wgpu_video_native::{Packet, ThumbnailVideo, validate_size};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Precision {
    /// First decodable picture after a backward seek. May be a GOP away.
    #[default]
    Fast,
    /// Last picture at or before the target, or the first if the target precedes it.
    Accurate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    fn validate(self) -> Result<()> {
        match self {
            Self::Fit(w, h) | Self::Exact(w, h) => validate_size(w, h),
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
        validate_size(size.0, size.1)?;
        Ok(size)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThumbnailRequest {
    pub position: Duration,
    pub size: Size,
    pub precision: Precision,
}

impl ThumbnailRequest {
    fn target(self) -> i64 {
        self.position.as_micros().min(i64::MAX as u128) as i64
    }
}

#[derive(Clone)]
pub struct ThumbnailOptions {
    /// Prefer SDR GPU leases on this device. CPU fallback produces packed RGBA8.
    pub device: Option<Arc<Device>>,
    /// A fixed video stream ID, independent of the player's adaptive selection.
    pub video: Option<i32>,
    /// Extra CRLF-terminated HTTP(S) header lines, including for HLS segments.
    pub headers: Option<String>,
    /// Software slice threads. Defaults to four. Set to one for a small CPU
    /// budget. Codecs without slice support may decode on a single thread.
    pub threads: u16,
}
impl Default for ThumbnailOptions {
    fn default() -> Self {
        Self {
            device: None,
            video: None,
            headers: None,
            threads: 4,
        }
    }
}

/// Cumulative work performed by a blocking extractor.
#[derive(Clone, Copy, Debug, Default)]
pub struct ThumbnailStats {
    pub seeks: u64,
    pub decoded_frames: u64,
    pub rendered_frames: u64,
    pub reused_keyframes: u64,
}

/// Identity of a seekable key packet and the requested output dimensions.
/// Scope host caches to one source, preview track and device. An individual
/// timestamp may repeat, so the byte offset is part of the identity too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ThumbnailKey {
    pub video: i32,
    pub pts: i64,
    pub offset: u64,
    pub size: (u32, u32),
}

/// A fast seek has already located the first packet. Drop on a cache hit,
/// or call [`render`](Self::render) to continue without seeking again.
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
    pub fn key(&self) -> Option<ThumbnailKey> {
        let p = self.first.as_ref().filter(|p| p.key)?;
        Some(ThumbnailKey {
            video: p.stream,
            pts: p.pts?,
            offset: p.position()?,
            size: self.size,
        })
    }

    /// Return an independently owned frame. A repeated key packet reuses the
    /// held picture even when the caller requests a different output size.
    pub fn render(self) -> Result<FrameLease> {
        let cancel = Cancellation::default();
        let cancel = self.cancel.unwrap_or(&cancel);
        cancel.check()?;
        let key = self.key().map(|k| (k.pts, k.offset));
        let session = self.input.session.as_mut().unwrap();
        let result = session.extract(self.request, self.size, self.first, key, cancel, self.stats);
        if let Err(error) = &result {
            self.input.recover(error);
        }
        result
    }
}

struct Input {
    url: String,
    options: ThumbnailOptions,
    session: Option<Session>,
}

impl Input {
    fn new(url: &str, options: ThumbnailOptions) -> Self {
        Self {
            url: url.into(),
            options,
            session: None,
        }
    }

    fn open(&mut self, cancel: &Cancellation) -> Result<&mut Session> {
        if let Some(session) = &self.session {
            cancel.register(session.source.interrupt());
        } else {
            self.session = Some(Session::open(&self.url, &self.options, cancel)?);
        }
        Ok(self.session.as_mut().unwrap())
    }

    fn recover(&mut self, error: &anyhow::Error) {
        if error.is::<worker::Cancelled>() {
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

impl ThumbnailDecoder {
    pub fn new(url: &str, options: ThumbnailOptions) -> Self {
        Self {
            main: Input::new(url, options),
            preview: None,
            stats: ThumbnailStats::default(),
        }
    }

    /// Route fast requests to an aligned, pregenerated video track. Use the
    /// same URL and another video ID for an embedded track. Accurate requests
    /// always use the original input. Headers and device are independent.
    /// Errors are returned without silently fetching the full-resolution video.
    pub fn with_preview_track(mut self, url: &str, options: ThumbnailOptions) -> Self {
        self.preview = Some(Box::new(Input::new(url, options)));
        self
    }

    /// Synchronously open and probe the original input. This does not decode
    /// a picture or initialize the rendering pipeline.
    pub fn open(&mut self) -> Result<&MediaInfo> {
        Ok(&self.main.open(&Cancellation::default())?.info)
    }

    pub fn stats(&self) -> ThumbnailStats {
        self.stats
    }

    /// Initialize the fast path, including the first decode, scale and GPU
    /// render, on a loader thread. Use the intended hover size and position.
    /// Use [`extract`](Self::extract) instead to retain the first image.
    pub fn prewarm(&mut self, position: Duration, size: Size) -> Result<()> {
        self.extract(ThumbnailRequest {
            position,
            size,
            precision: Precision::Fast,
        })
        .map(drop)
    }

    /// Resolve a fast request for a host cache lookup before decoding. This
    /// can perform I/O. Use a loader thread or a custom worker provider.
    pub fn prepare(&mut self, request: ThumbnailRequest) -> Result<PreparedThumbnail<'_>> {
        self.prepare_inner(request, None)
    }

    /// Cancellable form of [`prepare`](Self::prepare) for custom workers.
    pub fn prepare_with_cancel<'a>(
        &'a mut self,
        request: ThumbnailRequest,
        cancel: &'a Cancellation,
    ) -> Result<PreparedThumbnail<'a>> {
        self.prepare_inner(request, Some(cancel))
    }

    fn prepare_inner<'a>(
        &'a mut self,
        request: ThumbnailRequest,
        token: Option<&'a Cancellation>,
    ) -> Result<PreparedThumbnail<'a>> {
        request.size.validate()?;
        let cancel = Cancellation::default();
        let cancel = token.unwrap_or(&cancel);
        cancel.check()?;
        let input = match request.precision {
            Precision::Fast => self.preview.as_deref_mut().unwrap_or(&mut self.main),
            Precision::Accurate => &mut self.main,
        };
        let session = input.open(cancel)?;
        let size = request
            .size
            .dimensions(&session.info.tracks[session.track])?;
        let first = if request.precision == Precision::Fast {
            match session.seek_first(request.target(), cancel, &mut self.stats) {
                Ok(packet) => packet,
                Err(error) => {
                    input.recover(&error);
                    return Err(error);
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
    pub fn extract(&mut self, request: ThumbnailRequest) -> Result<FrameLease> {
        self.prepare(request)?.render()
    }

    /// Use the worker's cancellation token when wrapping this decoder in a
    /// custom provider, for example to encode the image before publication.
    pub fn extract_with_cancel(
        &mut self,
        request: ThumbnailRequest,
        cancel: &Cancellation,
    ) -> Result<FrameLease> {
        self.prepare_with_cancel(request, cancel)?.render()
    }

    /// Move this extractor (including any warmed decoder) onto a dedicated thread.
    pub fn into_worker(mut self, wake: Wake) -> Result<ThumbnailWorker> {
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
    fn open(url: &str, options: &ThumbnailOptions, cancel: &Cancellation) -> Result<Self> {
        ensure!(
            options.threads > 0,
            "thumbnail decoder needs at least one thread"
        );
        let mut source =
            Source::open_interruptible(url, options.headers.as_deref(), |interrupt| {
                cancel.register(interrupt)
            })?;
        cancel.check()?;
        let info = source.info();
        ensure!(info.seekable, "thumbnail input is not seekable");
        let track = info
            .tracks
            .iter()
            .position(|t| t.kind == Kind::Video && options.video.is_none_or(|id| t.id == id))
            .context("missing thumbnail video track")?;
        let id = info.tracks[track].id;
        source.select(id, -1, -1);
        let video = match source.thumbnail_video(id, options.device.clone(), options.threads) {
            Err(_) if options.device.is_some() => {
                source.thumbnail_video(id, None, options.threads)?
            }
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
        self.info.duration.map_or(target, |d| target.min(d - 1))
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
                Ok(Some(p)) if p.stream != self.info.tracks[self.track].id => continue,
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
            let mut packet = match first.take() {
                Some(p) => Some(p),
                None => self.read_video(cancel, &mut errors)?,
            };
            self.draining = packet.is_none();
            if let Err(e) = self.video.send(packet.as_mut()) {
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
