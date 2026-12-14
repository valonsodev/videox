//! Video playback for applications that own their render loop.
//!
//! Open a source with [`Player::open`] for CPU frames or pass a native device
//! to [`Player::with_options`]. Call [`Player::prepare_frame`] on redraw.
//! Use [`thumbnail`] for previews that leave the playhead in place.
//!
//! ```no_run
//! use wgpu_video::{Player, Event};
//!
//! let mut player = Player::open("movie.mkv")?;
//! player.play();
//! // On each redraw, keep the previous image if no new frame is due.
//! if let Some((_id, frame)) = player.prepare_frame(Default::default()) {
//!     println!("{}x{} at {} µs", frame.width, frame.height, frame.pts);
//! }
//! while let Some(event) = player.event() {
//!     if let Event::Error(message) = event {
//!         anyhow::bail!(message);
//!     }
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```

pub use wgpu_video_gpu::*;
pub use wgpu_video_native::{DecoderKind, Kind, MediaInfo, Source, SourceColor, Track};

mod audio;
pub mod thumbnail;
mod worker;
use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use wgpu_video_core::{Adaptive, Predictor, delta};
pub use wgpu_video_core::{Feedback, PresentationTiming};
use worker::{Job, Message, Start};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub video: i32,
    pub audio: i32,
    pub subtitle: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Auto,
    Track(i32),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    Hardware,
    SoftwareGpu,
    HardwareDownload,
    Software,
}
#[derive(Clone, Debug)]
pub enum Event {
    Warning(String),
    Error(String),
    Ended,
    Path(Path),
    QualityChanged(i32),
}
#[derive(Default, Debug, Clone)]
pub struct PlaybackStats {
    pub decoder: Option<DecoderKind>,
    /// Whether the last poll used an audio device clock.
    pub audio_clock: bool,
    /// Number of delivered frames selected while the audio clock was valid.
    pub audio_clock_frames: u64,
    pub frames: u64,
    pub dropped: u64,
    /// Subset of dropped frames skipped before color conversion and composition.
    pub skipped_before_render: u64,
    pub queued: usize,
    pub gpu_pass_ns: u64,
    pub mask_bytes: u64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub path: Option<Path>,
    pub feedback_count: u64,
    pub prediction_error_us: Option<i64>,
    pub media_skew_us: Option<i64>,
}
pub struct Options {
    pub device: Option<Arc<Device>>,
    pub hdr: bool,
    pub audio: bool,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    /// Extra HTTP(S) request header lines, each terminated by CRLF.
    /// FFmpeg also sends them for HLS playlists and segments.
    pub headers: Option<String>,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            device: None,
            hdr: false,
            audio: true,
            wake: Arc::new(|| {}),
            headers: None,
        }
    }
}

pub struct Player {
    url: String,
    info: MediaInfo,
    interrupt: wgpu_video_native::Interrupt,
    selection: Selection,
    options: Options,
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
    anchor: (Instant, i64),
    speed: f64,
    step_once: bool,
    stepped: bool,
    running: bool,
    ready: bool,
    eof: bool,
    ended: bool,
    next: Option<FrameLease>,
    predictor: Predictor,
    stats: PlaybackStats,
    last_end: i64,
    jobs: Option<Sender<Job>>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Player {
    /// Opens and probes the source synchronously. Call on a loader thread for
    /// network sources. Decoding, seeking and subsequent reads are asynchronous.
    /// Probe the source synchronously and create a paused player with CPU output.
    pub fn open(url: &str) -> Result<Self> {
        Self::with_options(url, Options::default())
    }
    /// Probe the source synchronously and start the playback workers. Call [`Self::play`] to advance.
    pub fn with_options(url: &str, options: Options) -> Result<Self> {
        let source = Source::open_with_headers(url, options.headers.as_deref())?;
        let interrupt = source.interrupt();
        let info = source.info();
        let selection = Selection {
            video: info.first(Kind::Video).context("no video stream")?,
            audio: if options.audio {
                info.first(Kind::Audio).unwrap_or(-1)
            } else {
                -1
            },
            subtitle: info.first(Kind::Subtitle).unwrap_or(-1),
        };
        let sound = Arc::<audio::Sound>::default();
        let mut events = VecDeque::new();
        let sink = if selection.audio >= 0 {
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
        let (jobs, worker) = worker::start(source);
        let mut p = Self {
            url: url.into(),
            info,
            interrupt,
            selection,
            options,
            quality: Quality::Auto,
            control: Arc::default(),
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
            anchor: (Instant::now(), 0),
            speed: 1.0,
            step_once: false,
            stepped: false,
            running: false,
            ready: false,
            eof: false,
            ended: false,
            next: None,
            predictor: Predictor::default(),
            stats: PlaybackStats::default(),
            last_end: 0,
            jobs: Some(jobs),
            worker: Some(worker),
        };
        p.restart(0, Start::Open);
        Ok(p)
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
        self.step_once = false;
        self.stepped = false;
        self.ready = false;
        self.eof = false;
        self.ended = false;
        self.last_end = target;
        self.anchor = (Instant::now(), target);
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
            tracks: self.selection,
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
            variants: self.variants(),
            live: !self.info.seekable,
        };
        if self.jobs.as_ref().unwrap().send(job).is_err() {
            self.events
                .push_back(Event::Error("demux worker stopped".into()));
        }
    }
    pub fn info(&self) -> &MediaInfo {
        &self.info
    }
    pub fn selection(&self) -> Selection {
        self.selection
    }

    /// Create an independent, lazy thumbnail decoder using the current video
    /// selection, HTTP headers and native device. Recreate it after switching
    /// sources, tracks or devices to pick up the new settings.
    pub fn thumbnail_decoder(&self) -> thumbnail::ThumbnailDecoder {
        thumbnail::ThumbnailDecoder::new(
            &self.url,
            thumbnail::ThumbnailOptions {
                video: Some(self.selection.video),
                device: self.options.device.clone(),
                headers: self.options.headers.clone(),
                ..Default::default()
            },
        )
    }
    pub fn stats(&self) -> &PlaybackStats {
        &self.stats
    }
    pub fn event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }
    pub fn playing(&self) -> bool {
        self.running
    }
    pub fn ended(&self) -> bool {
        self.ended
    }
    pub fn play(&mut self) {
        if self.ended && self.info.seekable {
            self.restart(0, Start::Seek)
        } else if self.stepped && self.info.seekable {
            self.restart(self.anchor.1.max(0), Start::Seek)
        }
        if !self.running {
            self.anchor.0 = Instant::now();
            self.running = true;
            self.sound.playing.store(self.ready, Ordering::Release)
        }
    }
    pub fn pause(&mut self) {
        let now = Instant::now();
        self.anchor = (now, self.time(now));
        self.running = false;
        self.step_once = false;
        self.sound.playing.store(false, Ordering::SeqCst);
        self.sound.invalidate_clock();
    }
    pub fn speed(&self) -> f64 {
        self.speed
    }
    /// Clamp finite playback rates to 0.25 through 4.0. Ignore nonfinite rates.
    pub fn set_speed(&mut self, speed: f64) {
        if !speed.is_finite() {
            return;
        }
        let speed = speed.clamp(0.25, 4.0);
        if (self.speed - speed).abs() < 1e-4 {
            return;
        }
        let now = Instant::now();
        self.anchor = (now, self.time(now));
        self.speed = speed;
        self.sound
            .speed
            .store((speed as f32).to_bits(), Ordering::Release);
    }
    /// Pause if playing and advance by one decoded video frame.
    pub fn step_forward(&mut self) {
        if self.ended {
            return;
        }
        if self.running {
            self.pause();
        }
        self.step_once = true;
    }
    /// Pause if playing and step back by one video frame duration.
    pub fn step_backward(&mut self) -> Result<()> {
        ensure!(self.info.seekable, "input is not seekable");
        if self.running {
            self.pause();
        }
        let now_pts = self.anchor.1.max(0);
        let frame_us = (self.last_end - now_pts).clamp(16_000, 100_000);
        let target = now_pts.saturating_sub(frame_us + 2_000);
        self.restart(target, Start::Seek);
        Ok(())
    }
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.sound.volume.load(Ordering::Relaxed))
    }
    pub fn set_volume(&self, v: f32) {
        if v.is_finite() {
            self.sound
                .volume
                .store(v.clamp(0., 1.).to_bits(), Ordering::Relaxed)
        }
    }
    pub fn seek(&mut self, position: Duration) -> Result<()> {
        ensure!(self.info.seekable, "input is not seekable");
        let target = position
            .as_micros()
            .min(self.info.duration.unwrap_or(i64::MAX) as u128) as i64;
        self.restart(target, Start::Seek);
        Ok(())
    }
    pub fn chapter(&mut self, index: usize) -> Result<()> {
        self.seek(Duration::from_micros(
            self.info
                .chapters
                .get(index)
                .context("unknown chapter")?
                .start
                .max(0) as u64,
        ))
    }
    pub fn select(&mut self, selection: Selection) -> Result<()> {
        for (kind, id) in [
            (Kind::Video, selection.video),
            (Kind::Audio, selection.audio),
            (Kind::Subtitle, selection.subtitle),
        ] {
            ensure!(
                (kind != Kind::Video && id == -1)
                    || self
                        .info
                        .tracks
                        .iter()
                        .any(|t| t.kind == kind && t.id == id),
                "unknown {kind:?} track"
            );
        }
        let target = self.time(Instant::now());
        if self.selection.subtitle != selection.subtitle {
            self.external = None;
        }
        if selection != self.selection {
            self.selection = selection;
            self.reconfigure(target);
        }
        Ok(())
    }
    fn reconfigure(&mut self, target: i64) {
        if self.info.seekable {
            self.restart(target, Start::Seek);
        } else {
            // Finish already queued live frames before replacing the decoders.
            self.drain.store(self.selection.video, Ordering::Release);
        }
    }
    pub fn external_subtitles(&mut self, path: Option<String>) {
        // External subtitles replace the embedded track, so selecting any
        // embedded track afterwards counts as a change and drops the file.
        if path.is_some() {
            self.selection.subtitle = -1;
        }
        self.external = path;
        self.reconfigure(self.time(Instant::now()));
    }
    /// Applies to subsequent renders, leaving queued frames and the demuxer intact.
    pub fn set_subtitle_delay(&mut self, us: i64) {
        self.control
            .delay
            .store(us.clamp(-86_400_000_000, 86_400_000_000), Ordering::Release);
    }
    /// Set the physical size of the video content box. The host chooses
    /// the aspect ratio. None restores source resolution on subsequent renders.
    pub fn set_output_size(&self, size: Option<(u32, u32)>) -> Result<()> {
        let packed = if let Some((w, h)) = size {
            wgpu_video_native::validate_size(w, h)?;
            ((w as u64) << 32) | h as u64
        } else {
            0
        };
        self.control.size.store(packed, Ordering::Release);
        Ok(())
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
            let resume = if self.running && self.ready {
                target.max(self.last_end)
            } else {
                target
            };
            self.restart(resume, Start::Replay);
        }
    }
    pub fn variants(&self) -> Vec<(i32, i64)> {
        self.info
            .tracks
            .iter()
            .filter(|t| t.kind == Kind::Video && t.bitrate > 0)
            .map(|t| (t.id, t.bitrate))
            .collect()
    }
    pub fn quality(&self) -> Quality {
        self.quality
    }
    pub fn set_quality(&mut self, q: Quality) -> Result<()> {
        if let Quality::Track(video) = q {
            self.switch(video)?;
        }
        self.quality = q;
        Ok(())
    }
    fn switch(&mut self, video: i32) -> Result<()> {
        let rate = self
            .info
            .tracks
            .iter()
            .find(|t| t.id == video && t.kind == Kind::Video && t.bitrate > 0)
            .context("unknown variant")?
            .bitrate;
        if video != self.selection.video {
            let mut s = self.selection;
            s.video = video;
            if s.audio >= 0
                && let Some(a) = self
                    .info
                    .tracks
                    .iter()
                    .find(|t| t.kind == Kind::Audio && t.bitrate == rate)
            {
                s.audio = a.id
            }
            self.select(s)?;
            self.events.push_back(Event::QualityChanged(video));
        }
        Ok(())
    }
    fn monotonic_time(&self, t: Instant) -> i64 {
        (self.anchor.1 + (delta(t, self.anchor.0) as f64 * self.speed).round() as i64).max(0)
    }
    fn time(&self, t: Instant) -> i64 {
        if !self.running || !self.ready {
            return self.anchor.1;
        }
        self.sound
            .time(t)
            .map_or_else(|| self.monotonic_time(t), |pts| pts.max(0))
    }
    pub fn position(&self) -> Duration {
        Duration::from_micros(self.time(Instant::now()).max(0) as u64)
    }
    // Let video continue on the monotonic clock while a failed audio
    // output is replaced. Opening a default device can block for seconds.
    fn recover_output(&mut self) {
        if !self.options.audio || self.ended {
            return;
        }
        if self.sink.is_some() && self.sound.failed.load(Ordering::Acquire) {
            self.sink.take();
            self.sound.invalidate_clock();
            self.events.push_back(Event::Warning(
                "audio output lost, retrying default device".into(),
            ));
            self.retry_audio = Instant::now();
        }
        if let Some(rx) = &self.reopening {
            match rx.try_recv() {
                Ok(Ok(sink)) => {
                    self.sink = Some(sink);
                    if self.selection.audio >= 0 {
                        self.reconfigure(self.time(Instant::now()));
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => return,
                _ => self.retry_audio = Instant::now() + Duration::from_secs(2),
            }
            self.reopening = None;
        }
        if self.sink.is_none()
            && self.selection.audio >= 0
            && self.running
            && Instant::now() >= self.retry_audio
        {
            let sound = self.sound.clone();
            sound.failed.store(false, Ordering::Release);
            let wake = self.options.wake.clone();
            let (tx, rx) = bounded(1);
            self.reopening = Some(rx);
            std::thread::spawn(move || {
                if tx.send(audio::Sink::open(sound)).is_ok() {
                    wake();
                }
            });
        }
    }
    /// Poll on the render thread. Retain the last texture on None. Associate
    /// the returned ID with the host surface commit for report_presented.
    /// Process worker messages and return the frame due at the predicted refresh.
    /// Keep the previous image on `None` and drain [`Self::event`] in either case.
    pub fn prepare_frame(&mut self, timing: PresentationTiming) -> Option<(u64, FrameLease)> {
        self.recover_output();
        let skipped = self.control.skipped.swap(0, Ordering::AcqRel);
        self.stats.skipped_before_render += skipped;
        self.stats.dropped += skipped;
        while let Ok(m) = self.messages.try_recv() {
            match m {
                Message::Warning(s) => self.events.push_back(Event::Warning(s)),
                Message::RetrySoftware(s) => {
                    self.events
                        .push_back(Event::Warning(format!("{s}, retrying software")));
                    self.set_output(None, false);
                    return None;
                }
                Message::Error(s) => {
                    self.events.push_back(Event::Error(s));
                    self.pause();
                }
                Message::Variant(id) => {
                    if self.running
                        && self.quality == Quality::Auto
                        && self.drain.load(Ordering::Acquire) < 0
                    {
                        let _ = self.switch(id);
                    }
                }
                Message::End => self.eof = true,
            }
        }
        let now = Instant::now();
        if self.next.is_none() {
            self.next = self.rx.try_recv().ok()
        }
        let starting = !self.ready;
        if starting && let Some(first) = &self.next {
            self.ready = true;
            self.anchor = (now, first.pts.max(0));
            self.sound.playing.store(self.running, Ordering::Release);
        }
        let audio = self.sound.clock(now);
        self.stats.audio_clock = audio.is_some();
        if self.running
            && let Some((audio_pts, _)) = audio
        {
            self.anchor = (now, audio_pts)
        }
        let predicted = self.predictor.predict(now, timing);
        let (target, active_speed) = if !self.running || !self.ready {
            (self.anchor.1, self.speed)
        } else if let Some((pts, sp)) = self.sound.clock(predicted) {
            (pts.max(0), sp)
        } else {
            (self.monotonic_time(predicted), self.speed)
        };
        if self.ready && self.running {
            let playhead = audio.map_or_else(|| self.monotonic_time(now), |(pts, _)| pts.max(0));
            self.control.playhead.store(playhead, Ordering::Release);
        }
        let mut due = None;
        let step_once = self.step_once && !self.running && !starting;
        if step_once && let Some(next) = self.next.take() {
            self.step_once = false;
            self.stepped = true;
            self.anchor = (now, next.pts.max(0));
            due = Some(next);
            self.next = self.rx.try_recv().ok();
        } else {
            let scaled_refresh =
                Duration::from_secs_f64(timing.refresh.as_secs_f64() * active_speed);
            while self.next.as_ref().is_some_and(|f| {
                if starting || !self.running {
                    return due.is_none() && f.pts <= target;
                }
                wgpu_video_core::frame_due(f.pts, target, f.duration, scaled_refresh, due.is_some())
            }) {
                if due.is_some() {
                    self.stats.dropped += 1
                }
                due = self.next.take();
                self.next = self.rx.try_recv().ok();
            }
        }
        self.stats.queued = self.rx.len() + usize::from(self.next.is_some());
        if self.eof
            && self.stats.queued == 0
            && due.is_none()
            && !self.ended
            && (self.time(now) >= self.last_end || self.step_once)
        {
            if self.drain.load(Ordering::Acquire) >= 0 {
                self.restart(self.last_end, Start::Drain);
                return None;
            }
            self.pause();
            self.ended = true;
            self.events.push_back(Event::Ended);
        }
        let f = due?;
        self.last_end = f.pts + f.duration.max(1);
        let gpu = matches!(f.pixels, Pixels::Gpu(_));
        let path = match (f.hardware, gpu) {
            (true, true) => Path::Hardware,
            (true, false) => Path::HardwareDownload,
            (false, true) => Path::SoftwareGpu,
            (false, false) => Path::Software,
        };
        if self.stats.path != Some(path) {
            self.events.push_back(Event::Path(path));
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
        self.predictor.record(id, now, predicted, target - f.pts);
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
    pub fn next_deadline(&self, timing: PresentationTiming) -> Option<Instant> {
        if !self.running || !self.ready {
            return None;
        }
        let now = Instant::now();
        let pts = self.next.as_ref().map(|f| f.pts).unwrap_or(self.last_end);
        let predicted = self.predictor.predict(now, timing);
        let (media, active_speed) = self
            .sound
            .clock(predicted)
            .unwrap_or_else(|| (self.monotonic_time(predicted), self.speed));
        let remaining = (pts - media).max(0) as f64;
        // Use the faster of current speaker speed and newly requested speed so
        // we never oversleep across a pending speed transition.
        let rate = active_speed.max(self.speed);
        let wait_us = (remaining / rate).clamp(1000.0, 100_000.0) as u64;
        Some(now + Duration::from_micros(wait_us))
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.sound.generation.fetch_add(1, Ordering::AcqRel);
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
    #[ignore = "requires an active audio output and scripts/fixture.sh"]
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
