//! The decode pipeline behind a player.
//!
//! One long-lived demux thread owns the source. Every seek or reconfiguration
//! sends it a [`Job`], which it runs with one video and one audio thread until
//! the job ends or is cancelled. Decoders are kept between jobs that can share
//! them.

mod budget;
mod live;
mod mailbox;
mod recovery;

pub(crate) use mailbox::LatestSender;
pub(crate) use recovery::{Recovery, is_invalid_data};

use crate::{
    Error, MediaError, PlaybackError,
    audio::{Block, Feed, Sound},
    settings::{RenderSettings, SharedSettings},
};
use anyhow::{Context, Result};
use budget::{Budget, Queued};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, select};
use live::LivePackets;
use std::{
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering, fence},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use videox_core::{Adaptive, Selection, SubtitleTrackId, Variant, VideoTrackId};
use videox_native::{AudioDecoder, Device, Frame, Source, VideoDecoder};

/// A frame this close before a seek target counts as the target. Containers
/// round timestamps to milliseconds.
pub(crate) const SEEK_TOLERANCE: i64 = 1_000;

/// How far before the target a step back seeks, to reach the picture before a
/// keyframe. HLS places segments by playlist time, which can be tens of
/// milliseconds away from the timestamps inside them.
const STEP_BACK_MARGIN: i64 = 500_000;

/// Packets each decoder can have queued. The [`Budget`] usually applies first.
const QUEUED_PACKETS: usize = 512;

pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

/// Why a pipeline starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// The source was just opened.
    Open,
    /// Move the source to the target first.
    Seek,
    /// Like `Seek`, but deliver the last picture before the target first.
    StepBack,
    /// A live source continues where the previous pipeline stopped reading.
    Drain,
    /// A live source goes back to a recent keyframe kept in memory.
    Replay,
}

impl Start {
    /// Whether the pipeline moves the source, which also makes it safe to
    /// interrupt the previous one in the middle of a read.
    pub fn seeks(self) -> bool {
        matches!(self, Self::Seek | Self::StepBack)
    }
}

/// Counters and requests that outlive a single pipeline.
#[derive(Default)]
pub(crate) struct Shared {
    pub settings: SharedSettings,
    /// Media time on screen in microseconds, `i64::MIN` before the first frame.
    pub playhead: AtomicI64,
    /// Late frames dropped before rendering, since the player last looked.
    pub skipped: AtomicU64,
}

/// Asks a live pipeline to stop at the next keyframe of a video track, so that
/// the following one can take over without a gap.
pub(crate) struct Handover(AtomicU32);

impl Handover {
    const NONE: u32 = u32::MAX;

    pub fn request(&self, video: VideoTrackId) {
        self.0.store(video.index(), Ordering::Release);
    }
    pub fn requested(&self) -> Option<VideoTrackId> {
        let index = self.0.load(Ordering::Acquire);
        (index != Self::NONE).then(|| VideoTrackId::from_index(index))
    }
}

impl Default for Handover {
    fn default() -> Self {
        Self(Self::NONE.into())
    }
}

/// A frame ready for presentation.
pub(crate) struct Rendered {
    pub frame: Frame,
    /// Revision of the [`SharedSettings`] it was rendered with.
    pub revision: u64,
}

pub(crate) enum Message {
    Warning(String),
    Error(PlaybackError),
    /// GPU decoding or rendering failed. Try again without the device.
    RetrySoftware(String),
    /// Measured throughput suggests another variant.
    Variant(VideoTrackId),
    /// Every video frame was sent.
    VideoEnd,
    /// Every audio block was sent. Carries the media time where they end, or
    /// `None` if there were none.
    AudioEnd(Option<i64>),
}

/// Everything one pipeline needs. The player keeps the other channel ends.
pub(crate) struct Job {
    pub generation: u64,
    /// Media time of the first frame to deliver, in microseconds.
    pub target: i64,
    pub start: Start,
    pub tracks: Selection,
    /// Subtitle file replacing the embedded track. Loading it again takes a new
    /// `Arc`, even for the same path.
    pub external: Option<Arc<Path>>,
    pub device: Option<Arc<Device>>,
    pub hdr: bool,
    pub audio: Option<Feed>,
    pub sound: Arc<Sound>,
    pub shared: Arc<Shared>,
    pub handover: Arc<Handover>,
    pub frames: Sender<Rendered>,
    pub events: Sender<Message>,
    /// Disconnects when the player moves on.
    pub cancel: Receiver<()>,
    pub wake: Wake,
    pub variants: Vec<Variant>,
    /// Whether the source cannot seek.
    pub live: bool,
}

/// A decoder's packet queue. A disconnected queue means cancellation or
/// failure. Only an explicit flush leads to an end-of-stream message.
enum Input {
    Packet(Queued),
    Flush,
}

pub(crate) fn same_device(a: &Option<Arc<Device>>, b: &Option<Arc<Device>>) -> bool {
    a.as_ref().map(Arc::as_ptr) == b.as_ref().map(Arc::as_ptr)
}

struct CachedVideo {
    decoder: VideoDecoder,
    video: VideoTrackId,
    subtitle: Option<SubtitleTrackId>,
    external: Option<Arc<Path>>,
    device: Option<Arc<Device>>,
    /// Whether the decoder uses `device`, instead of having fallen back.
    using_gpu: bool,
}

impl CachedVideo {
    fn fits(&self, job: &Job) -> bool {
        self.video == job.tracks.video
            && self.subtitle == job.tracks.subtitle
            && self.external.as_ref().map(Arc::as_ptr) == job.external.as_ref().map(Arc::as_ptr)
            && same_device(&self.device, &job.device)
    }
}

struct CachedAudio {
    decoder: AudioDecoder,
    track: videox_core::AudioTrackId,
    rate: u32,
    channels: u16,
}

#[derive(Default)]
struct Decoders {
    video: Option<CachedVideo>,
    audio: Option<CachedAudio>,
}

/// Closing the channel stops every thread of a pipeline.
struct Abort(Mutex<Option<Sender<()>>>);

impl Abort {
    fn new() -> (Self, Receiver<()>) {
        let (tx, rx) = bounded(0);
        (Self(Mutex::new(Some(tx))), rx)
    }
    fn trigger(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

impl Job {
    /// Whether the player still waits for this pipeline.
    fn is_current(&self) -> bool {
        self.sound.generation.load(Ordering::SeqCst) == self.generation
    }

    fn notify(&self, msg: Message) {
        // Quality suggestions can be superseded, terminal states cannot.
        if matches!(msg, Message::Variant(_)) {
            let _ = self.events.try_send(msg);
        } else {
            select! {
                send(self.events, msg) -> _ => (),
                recv(self.cancel) -> _ => return,
            }
        }
        (self.wake)();
    }

    fn recover(&self, errors: &mut Recovery, stream: &str, e: anyhow::Error) -> Result<()> {
        if errors.reject(e)? {
            self.notify(Message::Warning(format!("skipping corrupt {stream} data")));
        }
        Ok(())
    }

    /// Whether playback already moved past this picture. Rendering it would
    /// only make the next one late too.
    fn is_late(&self, pts: i64, duration: i64) -> bool {
        if !self.sound.playing.load(Ordering::Acquire) {
            return false;
        }
        let now = self
            .sound
            .time(Instant::now())
            .unwrap_or_else(|| self.shared.playhead.load(Ordering::Acquire));
        now.saturating_sub(pts) > duration.max(50_000)
    }

    /// Render the received picture and hand it to the player. Returns whether
    /// to keep going.
    fn deliver(
        &self,
        decoder: &mut VideoDecoder,
        (revision, settings): &mut (u64, RenderSettings),
        abort: &Receiver<()>,
    ) -> Result<bool> {
        if *revision != self.shared.settings.revision() {
            (*revision, *settings) = self.shared.settings.snapshot();
            decoder.set_subtitle_style(settings.subtitle_style.as_ref());
        }
        let delay = settings.subtitle_delay.as_micros();
        let rendered = Rendered {
            frame: decoder.render_at(self.hdr, delay, settings.output_size)?,
            revision: *revision,
        };
        let sent = select! {
            recv(self.cancel) -> _ => false,
            recv(abort) -> _ => false,
            send(self.frames, rendered) -> sent => sent.is_ok(),
        };
        if sent {
            (self.wake)();
        }
        Ok(sent)
    }

    fn video(
        &self,
        decoder: &mut VideoDecoder,
        rx: &Receiver<Input>,
        abort: &Receiver<()>,
    ) -> Result<()> {
        let mut errors = Recovery::default();
        let mut settings = self.shared.settings.snapshot();
        decoder.set_subtitle_style(settings.1.subtitle_style.as_ref());
        let mut delivered = false;
        loop {
            let packet = select! {
                recv(self.cancel) -> _ => return Ok(()),
                recv(abort) -> _ => return Ok(()),
                recv(rx) -> input => match input {
                    Ok(Input::Packet(packet)) => Some(packet),
                    Ok(Input::Flush) => None,
                    Err(_) => return Ok(()),
                }
            };
            // Embedded subtitle cues share the video queue and renderer.
            let sent = match packet.as_deref() {
                Some(p) if decoder.is_subtitle(p) => decoder.send_subtitle(p),
                p => decoder.send(p),
            };
            let draining = packet.is_none();
            if let Err(e) = sent {
                self.recover(&mut errors, "video", e)?;
                if draining {
                    break;
                }
                continue;
            }
            loop {
                let pts = match decoder.receive() {
                    Ok(Some(pts)) => pts,
                    Ok(None) => break,
                    Err(e) => {
                        self.recover(&mut errors, "video", e)?;
                        continue;
                    }
                };
                if pts.saturating_add(SEEK_TOLERANCE) < self.target {
                    errors.succeeded();
                    decoder.stash()?;
                    continue;
                }
                // Reference pictures have to be decoded, but color conversion,
                // subtitles and the upload can be skipped.
                if !draining && self.is_late(pts, decoder.frame_duration()) {
                    errors.succeeded();
                    self.shared.skipped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                if self.start == Start::StepBack && !delivered && decoder.unstash() {
                    match self.deliver(decoder, &mut settings, abort) {
                        Ok(true) => {}
                        Ok(false) => return Ok(()),
                        Err(e) => self.recover(&mut errors, "video", e)?,
                    }
                    // Go on with the picture just received.
                    decoder.unstash();
                }
                match self.deliver(decoder, &mut settings, abort) {
                    Ok(true) => errors.succeeded(),
                    Ok(false) => return Ok(()),
                    Err(e) => {
                        self.recover(&mut errors, "video", e)?;
                        continue;
                    }
                }
                delivered = true;
            }
            if draining {
                break;
            }
        }
        // The target lies past the last picture. Show that one, not nothing.
        if !delivered
            && !self.live
            && decoder.unstash()
            && let Err(e) = self.deliver(decoder, &mut settings, abort)
        {
            self.recover(&mut errors, "video", e)?;
        }
        self.notify(Message::VideoEnd);
        Ok(())
    }

    /// Returns the media time where the queued audio ends.
    fn audio(
        &self,
        feed: &Feed,
        decoder: &mut AudioDecoder,
        rx: &Receiver<Input>,
        abort: &Receiver<()>,
    ) -> Result<Option<i64>> {
        let mut errors = Recovery::default();
        let samples_per_second = i64::from(feed.rate) * i64::from(feed.channels);
        let mut end = None;
        let mut data = feed.buffer();
        loop {
            // The demuxer closes this queue at the end of input.
            let packet = select! {
                recv(self.cancel) -> _ => return Ok(end),
                recv(abort) -> _ => return Ok(end),
                recv(rx) -> input => match input {
                    Ok(Input::Packet(packet)) => Some(packet),
                    _ => None,
                }
            };
            if let Err(e) = decoder.send(packet.as_deref()) {
                self.recover(&mut errors, "audio", e)?;
                if packet.is_none() {
                    return Ok(end);
                }
                continue;
            }
            loop {
                let mut pts = match decoder.receive(&mut data) {
                    Ok(Some(pts)) => pts,
                    Ok(None) => break,
                    Err(e) => {
                        self.recover(&mut errors, "audio", e)?;
                        continue;
                    }
                };
                errors.succeeded();
                let length = data.len() as i64 * 1_000_000 / samples_per_second.max(1);
                end = Some(pts.saturating_add(length));
                if pts < self.target {
                    let frames =
                        self.target.abs_diff(pts) as u128 * u128::from(feed.rate) / 1_000_000;
                    let trim = frames * u128::from(feed.channels);
                    if trim >= data.len() as u128 {
                        continue;
                    }
                    data.drain(..trim as usize);
                    pts = self.target;
                }
                let block = Block {
                    generation: self.generation,
                    pts,
                    data: std::mem::replace(&mut data, feed.buffer()),
                };
                if !self.play(feed, block, abort) {
                    return Ok(end);
                }
            }
            if packet.is_none() {
                return Ok(end);
            }
        }
    }

    /// Queue a block. Returns whether to keep going.
    fn play(&self, feed: &Feed, block: Block, abort: &Receiver<()>) -> bool {
        loop {
            // A lost device stops consuming blocks, but does not disconnect.
            if self.sound.failed.load(Ordering::Acquire) || !self.is_current() {
                return false;
            }
            select! {
                recv(self.cancel) -> _ => return false,
                recv(abort) -> _ => return false,
                send(feed.blocks, block) -> sent => return sent.is_ok(),
                default(Duration::from_millis(25)) => (),
            }
        }
    }

    fn demux(
        &self,
        source: &mut Source,
        live: &mut LivePackets,
        video: Sender<Input>,
        audio: Sender<Input>,
        abort: &Receiver<()>,
    ) -> Result<()> {
        // Either queue draining can change the read-ahead limit. Buffer a
        // wake even if a packet drops between the full check and select.
        let (released, space) = bounded(1);
        let video_budget = Arc::new(Budget::new(released.clone()));
        let audio_budget = Arc::new(Budget::new(released));
        let video_track = self.tracks.video.index();
        let audio_track = self.tracks.audio.map(|t| t.index());
        let subtitle_track = self.tracks.subtitle.map(|t| t.index());

        let mut throughput = (self.variants.len() > 1).then(Throughput::default);
        let mut errors = Recovery::default();
        let mut wait_key = matches!(self.start, Start::Replay | Start::Drain);
        let mut started = false;
        let mut requested = None;
        live.begin(self.start, self.tracks.video, self.target);
        let stopped =
            || !self.is_current() || !matches!(abort.try_recv(), Err(TryRecvError::Empty));
        loop {
            if stopped() {
                return Ok(());
            }
            // Keep the original playlist active until a keyframe arrives on
            // the new one. Disabling it first can lose an entire HLS segment.
            let desired = self.handover.requested();
            if desired != requested {
                if requested.is_some() {
                    self.select_streams(source);
                }
                if let Some(video) = desired {
                    source.enable(video);
                }
                requested = desired;
            }
            let replaying = live.is_replaying();
            let reading = Instant::now();
            let mut packet = match live.next(source) {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(_) if stopped() => return Ok(()),
                Err(e) => {
                    self.recover(&mut errors, "input", e)?;
                    continue;
                }
            };
            errors.succeeded();
            let stream = packet.stream();
            if started && packet.key && requested.is_some_and(|t| t.index() == stream) {
                live.put_back(packet, replaying);
                break;
            }
            if stream == video_track {
                if wait_key && !packet.key {
                    continue;
                }
                wait_key = false;
                started = true;
            }
            // A long subtitle cue is concurrent with the video timeline.
            if Some(stream) == subtitle_track {
                packet.duration = 0;
            }
            if !replaying && let Some(throughput) = &mut throughput {
                throughput.read(packet.size, reading.elapsed());
                if stream == video_track
                    && packet.key
                    && let Some(better) = throughput.sample(
                        &self.variants,
                        self.tracks.video,
                        video_budget.buffered(),
                    )
                {
                    self.notify(Message::Variant(better));
                }
            }
            let is_audio = Some(stream) == audio_track;
            let (tx, budget, other) = if stream == video_track || Some(stream) == subtitle_track {
                let other = audio_track.is_some().then_some(audio_budget.as_ref());
                (&video, &video_budget, other)
            } else if is_audio {
                (&audio, &audio_budget, Some(video_budget.as_ref()))
            } else {
                continue;
            };
            if self.live && !replaying {
                // Capture before backpressure, including the packet held when
                // cancellation arrives while a queue is full.
                let playhead = self.shared.playhead.load(Ordering::Acquire);
                live.retain(&packet, self.tracks.video, playhead);
            }
            while budget.full(other, self.live) {
                select! {
                    recv(self.cancel) -> _ => return Ok(()),
                    recv(abort) -> _ => return Ok(()),
                    recv(space) -> _ => (),
                }
            }
            select! {
                recv(self.cancel) -> _ => return Ok(()),
                recv(abort) -> _ => return Ok(()),
                // Video goes on when the audio decoder gave up.
                send(tx, Input::Packet(budget.queue(packet))) -> sent => {
                    if sent.is_err() && !is_audio {
                        return Ok(());
                    }
                }
            }
        }
        select! {
            recv(self.cancel) -> _ => (),
            recv(abort) -> _ => (),
            send(video, Input::Flush) -> _ => (),
        }
        Ok(())
    }

    fn select_streams(&self, source: &mut Source) {
        let tracks = &self.tracks;
        source.select(Some(tracks.video), tracks.audio, tracks.subtitle);
    }

    fn open_video(&self, source: &Source, device: Option<Arc<Device>>) -> Result<VideoDecoder> {
        let video = self.tracks.video;
        let (opened, what) = if let Some(path) = &self.external {
            (
                source.video_with_sidecar(video, path, device.clone()),
                "external subtitles",
            )
        } else if let Some(track) = self.tracks.subtitle {
            (
                source.video(video, Some(track), device.clone()),
                "embedded subtitles",
            )
        } else {
            return source.video(video, None, device);
        };
        opened.or_else(|e| {
            // Blame the subtitles only if the video opens without them.
            let plain = source.video(video, None, device)?;
            self.notify(Message::Warning(format!("could not open {what}: {e:#}")));
            Ok(plain)
        })
    }

    /// The previous video decoder if it fits, or else a new one.
    fn video_decoder(&self, source: &Source, cache: &mut Decoders) -> Result<CachedVideo> {
        // Free a decoder that does not fit before opening its replacement. Both
        // at once would need twice the surfaces and frame buffers.
        if let Some(mut cached) = cache.video.take().filter(|c| c.fits(self)) {
            cached.decoder.flush();
            return Ok(cached);
        }
        let (decoder, using_gpu) = match self.open_video(source, self.device.clone()) {
            Ok(decoder) => (decoder, self.device.is_some()),
            Err(e) if self.device.is_some() => {
                let decoder = self
                    .open_video(source, None)
                    .context("opening video decoder without GPU")?;
                self.notify(Message::Warning(format!(
                    "video initialization failed with GPU, using software: {e:#}"
                )));
                (decoder, false)
            }
            Err(e) => return Err(e),
        };
        Ok(CachedVideo {
            decoder,
            video: self.tracks.video,
            subtitle: self.tracks.subtitle,
            external: self.external.clone(),
            device: self.device.clone(),
            using_gpu,
        })
    }

    /// The previous audio decoder if it fits, or else a new one. `None` plays
    /// without sound.
    fn audio_decoder(&self, source: &Source, cache: &mut Decoders) -> Option<CachedAudio> {
        let cached = cache.audio.take();
        let (feed, track) = (self.audio.as_ref()?, self.tracks.audio?);
        let fits =
            |c: &CachedAudio| (c.track, c.rate, c.channels) == (track, feed.rate, feed.channels);
        if let Some(mut cached) = cached.filter(fits) {
            cached.decoder.flush();
            return Some(cached);
        }
        match source.audio(track, feed.rate, feed.channels) {
            Ok(decoder) => Some(CachedAudio {
                decoder,
                track,
                rate: feed.rate,
                channels: feed.channels,
            }),
            Err(e) => {
                self.notify(Message::Warning(format!("could not open audio: {e:#}")));
                None
            }
        }
    }

    fn run(
        &mut self,
        source: &mut Source,
        live: &mut LivePackets,
        cache: &mut Decoders,
    ) -> Result<()> {
        if !self.is_current() {
            return Ok(());
        }
        source.interrupt().set(false);
        // Pair with Player::restart and Drop, so that clearing the interrupt
        // cannot move past the second generation check.
        fence(Ordering::SeqCst);
        if !self.is_current() {
            return Ok(());
        }
        source.reset_io();
        if self.audio.is_none() {
            self.tracks.audio = None;
        }
        if self.external.is_some() {
            self.tracks.subtitle = None;
        }
        let mut video = self.video_decoder(source, cache)?;
        if !video.decoder.reads_subtitles() {
            self.tracks.subtitle = None;
        }
        self.select_streams(source);
        // A keyframe at the target does not lead to the picture before it.
        let position = match self.start {
            Start::StepBack => (self.target - STEP_BACK_MARGIN).max(0),
            _ => self.target,
        };
        if self.start.seeks()
            && let Err(e) = source.seek_video(&mut video.decoder, position)
        {
            if !self.is_current() {
                // Interrupted by the next seek, which can use this decoder.
                cache.video = Some(video);
                return Ok(());
            }
            return Err(e).context("seek");
        }
        let mut audio = self.audio_decoder(source, cache);
        if audio.is_none() && self.tracks.audio.take().is_some() {
            self.select_streams(source);
        }

        let (video_tx, video_rx) = bounded(QUEUED_PACKETS);
        let (audio_tx, audio_rx) = bounded(QUEUED_PACKETS);
        let (abort, aborted) = Abort::new();
        let using_gpu = video.using_gpu;
        let (video_ok, audio_ok) = std::thread::scope(|scope| {
            let video = scope.spawn(|| {
                let result = self.video(&mut video.decoder, &video_rx, &aborted);
                // Unblock the demuxer. Nothing reads this queue any more.
                drop(video_rx);
                let Err(e) = result else { return true };
                self.notify(if using_gpu && !is_invalid_data(&e) {
                    Message::RetrySoftware(format!("video: {e:#}"))
                } else {
                    Message::Error(PlaybackError::Video(MediaError(e)))
                });
                abort.trigger();
                false
            });
            let audio = match (&self.audio, audio.as_mut()) {
                (Some(feed), Some(audio)) => Some(scope.spawn(|| {
                    let result = self.audio(feed, &mut audio.decoder, &audio_rx, &aborted);
                    drop(audio_rx);
                    let ok = result.is_ok();
                    let end = result.unwrap_or_else(|e| {
                        self.notify(Message::Warning(format!("audio: {e:#}")));
                        None
                    });
                    self.notify(Message::AudioEnd(end));
                    ok
                })),
                _ => {
                    self.notify(Message::AudioEnd(None));
                    None
                }
            };
            if let Err(e) = self.demux(source, live, video_tx, audio_tx, &aborted) {
                if self.is_current() {
                    self.notify(Message::Error(PlaybackError::Input(MediaError(e))));
                }
                abort.trigger();
            }
            let video_ok = video.join().unwrap_or_else(|_| {
                self.notify(Message::Error(PlaybackError::WorkerStopped));
                false
            });
            let audio_ok = audio.is_some_and(|thread| thread.join().unwrap_or(false));
            (video_ok, audio_ok)
        });
        cache.video = video_ok.then_some(video);
        cache.audio = audio.filter(|_| audio_ok);
        Ok(())
    }
}

/// Measures download speed between video keyframes.
#[derive(Default)]
struct Throughput {
    adaptive: Adaptive,
    elapsed: Duration,
    bytes: u64,
    /// The first group of pictures can come from memory.
    warm: bool,
}

impl Throughput {
    /// Account for one read, without the time spent waiting for the decoders.
    fn read(&mut self, size: usize, elapsed: Duration) {
        self.elapsed += elapsed;
        self.bytes += size as u64;
    }
    /// Complete a sample at a keyframe, so that fast links still produce
    /// regular observations. Returns a better variant, if any.
    fn sample(
        &mut self,
        variants: &[Variant],
        current: VideoTrackId,
        buffered: Duration,
    ) -> Option<VideoTrackId> {
        let (bytes, elapsed) = (
            std::mem::take(&mut self.bytes),
            std::mem::take(&mut self.elapsed),
        );
        if !std::mem::replace(&mut self.warm, true) {
            return None;
        }
        self.adaptive.observe(bytes, elapsed);
        self.adaptive.choose(variants, current, buffered)
    }
}

/// Start the demux thread. It stops when the returned sender is dropped.
pub(crate) fn start(mut source: Source) -> Result<(LatestSender<Job>, JoinHandle<()>), Error> {
    let (tx, rx) = mailbox::latest::<Job>();
    let thread = std::thread::Builder::new()
        .name("video-demux".into())
        .spawn(move || {
            let mut live = LivePackets::default();
            let mut cache = Decoders::default();
            while let Some(mut job) = rx.recv() {
                if let Err(e) = job.run(&mut source, &mut live, &mut cache)
                    && job.is_current()
                {
                    job.notify(Message::Error(PlaybackError::Setup(MediaError(e))));
                }
            }
        })
        .map_err(Error::Spawn)?;
    Ok((tx, thread))
}
