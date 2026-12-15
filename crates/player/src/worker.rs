use super::*;
use videox_native::{AudioDecoder, Packet, VideoDecoder};

// A permit travels with the compressed packet and returns its budget
// even when a seek discards an entire channel.
struct Budget {
    bytes: AtomicU64,
    micros: AtomicU64,
    released: Sender<()>,
}
struct Queued {
    packet: Packet,
    budget: Arc<Budget>,
}
impl Drop for Queued {
    fn drop(&mut self) {
        self.budget.release(self.packet.size, self.packet.duration);
    }
}
impl Budget {
    fn new(released: Sender<()>) -> Self {
        Self {
            bytes: 0.into(),
            micros: 0.into(),
            released,
        }
    }
    fn release(&self, size: usize, duration: i64) {
        self.bytes.fetch_sub(size as u64, Ordering::SeqCst);
        self.micros
            .fetch_sub(duration.max(0) as u64, Ordering::SeqCst);
        // One pending wake covers all releases. Never block a decoder.
        let _ = self.released.try_send(());
    }
    fn queue(self: &Arc<Self>, packet: Packet) -> Queued {
        self.bytes.fetch_add(packet.size as u64, Ordering::Relaxed);
        self.micros
            .fetch_add(packet.duration.max(0) as u64, Ordering::Relaxed);
        Queued {
            packet,
            budget: self.clone(),
        }
    }
    fn full(&self, other: Option<&Budget>, live: bool) -> bool {
        // Allow limited read-ahead through runs of poorly interleaved
        // packets. The byte and channel capacity limits always apply.
        let starved = other.is_some_and(|b| b.micros.load(Ordering::SeqCst) < 250_000);
        let limit = match (live, starved) {
            (true, false) => 1_500_000,
            (false, true) => 8_000_000,
            _ => 3_000_000,
        };
        self.bytes.load(Ordering::SeqCst) >= 32 * 1024 * 1024
            || self.micros.load(Ordering::SeqCst) >= limit
    }
}

#[derive(Default)]
pub(super) struct Control {
    pub delay: AtomicI64,
    pub size: AtomicU64,
    pub playhead: AtomicI64,
    pub skipped: AtomicU64,
    /// The viewer's text subtitle style, `None` for each track's own.
    pub style: std::sync::Mutex<Option<SubtitleStyle>>,
    /// Bumped on every style change, so decoders restyle once.
    pub style_version: AtomicU64,
    /// Where text subtitles sit on the newest rendered picture, packed by
    /// [`pack_bounds`], or 0 for none.
    pub sub_bounds: AtomicU64,
}

/// Four fractions in 16 bits each, with the lowest bit of the width forced on
/// so a box never packs to 0, which means none.
pub(super) fn pack_bounds(bounds: Option<[f32; 4]>) -> u64 {
    let Some(b) = bounds else { return 0 };
    let q = |v: f32| u64::from((v.clamp(0.0, 1.0) * 65535.0).round() as u16);
    (q(b[0]) << 48) | (q(b[1]) << 32) | ((q(b[2]) | 1) << 16) | q(b[3])
}

pub(super) fn unpack_bounds(packed: u64) -> Option<[f32; 4]> {
    if packed == 0 {
        return None;
    }
    let f = |shift: u32| ((packed >> shift) & 0xFFFF) as f32 / 65535.0;
    Some([f(48), f(32), f(16), f(0)])
}

// FFmpeg can reject a single damaged access unit and decode the next
// packet normally. Bound the retry loop even when draining at EOF.
pub(super) fn is_invalid_data(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<videox_native::InvalidData>())
}

#[derive(Default)]
pub(super) struct Recovery(u8);
impl Recovery {
    pub(super) fn reject(&mut self, e: anyhow::Error) -> Result<bool> {
        if !is_invalid_data(&e) {
            return Err(e);
        }
        self.0 += 1;
        if self.0 >= 16 {
            return Err(e.context("16 consecutive media errors"));
        }
        Ok(self.0 == 1)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Start {
    Open,
    Seek,
    Drain,
    Replay,
}

// Only the demux owner touches this cache. Hold references to compressed
// data, never decoded images. The replay cursor survives a second device
// replacement even if the first replay has not caught up to the network.
#[derive(Default)]
struct LivePackets {
    history: VecDeque<Packet>,
    bytes: usize,
    cursor: usize,
    pending: Option<Packet>,
}
impl LivePackets {
    fn begin(&mut self, start: Start, video: i32, target: i64) {
        if start == Start::Drain && self.cursor < self.history.len() {
            // A second reconfiguration interrupted replay at a cached keyframe.
            return;
        }
        if start != Start::Replay {
            self.history.clear();
            self.bytes = 0;
            self.cursor = 0;
            return;
        }
        let key = |p: &Packet| p.stream() == video && p.key;
        self.cursor = self
            .history
            .iter()
            .rposition(|p| key(p) && p.pts.is_some_and(|pts| pts <= target))
            .or_else(|| self.history.iter().position(key))
            .unwrap_or(self.history.len());
    }

    fn retain(&mut self, packet: &Packet, video: i32, playhead: i64) {
        const MAX_BYTES: usize = 32 * 1024 * 1024;
        const MAX_PACKETS: usize = 1024;
        // Retire old groups of pictures once a newer keyframe has played.
        if packet.stream() == video
            && packet.key
            && let Some(index) = self.history.iter().rposition(|p| {
                p.stream() == video && p.key && p.pts.is_some_and(|pts| pts <= playhead)
            })
        {
            for old in self.history.drain(..index) {
                self.bytes -= old.size;
            }
        }
        if packet.size <= MAX_BYTES
            && let Some(copy) = packet.try_clone()
        {
            while self.bytes + packet.size > MAX_BYTES || self.history.len() >= MAX_PACKETS {
                self.bytes -= self.history.pop_front().unwrap().size;
            }
            self.bytes += packet.size;
            self.history.push_back(copy);
        } else {
            // Never replay through a gap in the compressed reference chain.
            self.history.clear();
            self.bytes = 0;
        }
        self.cursor = self.history.len();
    }

    fn next(&mut self, source: &mut Source) -> Result<Option<Packet>> {
        if let Some(packet) = self.history.get(self.cursor) {
            self.cursor += 1;
            return Ok(Some(packet.try_clone().context("retaining live packet")?));
        }
        self.pending
            .take()
            .map_or_else(|| source.read(), |p| Ok(Some(p)))
    }
}

// A disconnected queue signals cancellation or failure. Only an explicit
// flush after EOF or a planned track switch may publish Message::End.
enum Input {
    Packet(Queued),
    Flush,
}

pub(super) struct Job {
    pub generation: u64,
    pub target: i64,
    pub start: Start,
    pub tracks: Tracks,

    pub device: Option<Arc<Device>>,
    pub audio: Option<(u32, u16, Sender<audio::Block>)>,
    pub hdr: bool,
    pub control: Arc<Control>,
    pub drain: Arc<AtomicI32>,
    pub external: Option<String>,
    pub frames: Sender<FrameLease>,
    pub events: Sender<Message>,
    pub cancel: Receiver<()>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    pub sound: Arc<audio::Sound>,
    pub variants: Vec<(i32, i64)>,
    pub live: bool,
}

pub(super) enum Message {
    Warning(String),
    Error(PlaybackError),
    RetrySoftware(String),
    Variant(i32),
    End,
}
struct CachedVideo {
    video: i32,
    subtitle: i32,
    device: Option<Arc<Device>>,
    using_gpu: bool,
    decoder: VideoDecoder,
}
struct CachedAudio {
    audio: i32,
    rate: u32,
    channels: u16,
    decoder: AudioDecoder,
}
#[derive(Default)]
struct Decoders {
    video: Option<CachedVideo>,
    audio: Option<CachedAudio>,
}
fn same_device(a: &Option<Arc<Device>>, b: &Option<Arc<Device>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

impl Job {
    fn notify(&self, msg: Message) {
        // Quality suggestions can be superseded, terminal states cannot.
        if matches!(msg, Message::Variant(_)) {
            let _ = self.events.try_send(msg);
        } else {
            crossbeam_channel::select! {
                send(self.events,msg) -> _ => (),
                recv(self.cancel) -> _ => return,
            }
        }
        (self.wake)();
    }
    fn recover(&self, state: &mut Recovery, stream: &str, e: anyhow::Error) -> Result<()> {
        if state.reject(e)? {
            self.notify(Message::Warning(format!("skipping corrupt {stream} data")));
        }
        Ok(())
    }

    fn video(
        &self,
        decoder: &mut VideoDecoder,
        rx: Receiver<Input>,
        abort: &Receiver<()>,
    ) -> Result<()> {
        let mut errors = Recovery::default();
        // A cached decoder may carry an older style, so restyle on entry.
        let mut styled = None;
        loop {
            let version = self.control.style_version.load(Ordering::Acquire);
            if styled != Some(version) {
                let style = self
                    .control
                    .style
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                decoder.set_subtitle_style(style.as_ref());
                styled = Some(version);
            }
            let packet = crossbeam_channel::select! {
                recv(self.cancel)->_=>return Ok(()),
                recv(abort)->_=>return Ok(()),
                recv(rx)->p=>match p {
                    Ok(Input::Packet(packet)) => Some(packet),
                    Ok(Input::Flush) => None,
                    Err(_) => return Ok(()),
                }
            };
            // Embedded subtitle cues share the video queue and renderer.
            let sent = match packet.as_ref() {
                Some(q) if decoder.is_subtitle(&q.packet) => decoder.send_subtitle(&q.packet),
                p => decoder.send(p.map(|q| &q.packet)),
            };
            if let Err(e) = sent {
                self.recover(&mut errors, "video", e)?;
                if packet.is_none() {
                    self.notify(Message::End);
                    return Ok(());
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
                if pts.saturating_add(1000) < self.target {
                    errors.0 = 0;
                    continue;
                }
                // Keep decoding reference pictures, but avoid the expensive
                // color, subtitle and upload work when already behind playback.
                if self.sound.playing.load(Ordering::Acquire) && packet.is_some() {
                    let now = self
                        .sound
                        .time(Instant::now())
                        .unwrap_or_else(|| self.control.playhead.load(Ordering::Acquire));
                    if now.saturating_sub(pts) > decoder.frame_duration().max(50_000) {
                        errors.0 = 0;
                        self.control.skipped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                }
                let size = self.control.size.load(Ordering::Acquire);
                let dims = (size != 0).then_some(((size >> 32) as u32, size as u32));
                let frame = match decoder.render_at(
                    self.hdr,
                    self.control.delay.load(Ordering::Acquire),
                    dims,
                ) {
                    Ok(frame) => frame,
                    Err(e) => {
                        self.recover(&mut errors, "video", e)?;
                        continue;
                    }
                };
                errors.0 = 0;
                self.control
                    .sub_bounds
                    .store(pack_bounds(decoder.subtitle_bounds()), Ordering::Release);
                crossbeam_channel::select! {
                    recv(self.cancel)->_=>return Ok(()),
                    recv(abort)->_=>return Ok(()),
                    send(self.frames,frame)->r=>if r.is_err(){return Ok(())}
                }
                (self.wake)();
            }
            if packet.is_none() {
                self.notify(Message::End);
                return Ok(());
            }
        }
    }
    fn audio(
        &self,
        decoder: &mut AudioDecoder,
        rx: Receiver<Input>,
        abort: &Receiver<()>,
    ) -> Result<()> {
        let mut errors = Recovery::default();
        let (rate, ch, tx) = self.audio.as_ref().unwrap();
        loop {
            let packet = crossbeam_channel::select! {
                recv(self.cancel)->_=>return Ok(()),
                recv(abort)->_=>return Ok(()),
                recv(rx)->p=>match p {
                    Ok(Input::Packet(packet)) => Some(packet),
                    _ => None,
                }
            };
            if let Err(e) = decoder.send(packet.as_ref().map(|q| &q.packet)) {
                self.recover(&mut errors, "audio", e)?;
                if packet.is_none() {
                    return Ok(());
                }
                continue;
            }
            loop {
                let (mut pts, mut data) = match decoder.receive() {
                    Ok(Some(block)) => block,
                    Ok(None) => break,
                    Err(e) => {
                        self.recover(&mut errors, "audio", e)?;
                        continue;
                    }
                };
                errors.0 = 0;
                if pts < self.target {
                    let trim = (self.target.abs_diff(pts) as u128 * *rate as u128 / 1_000_000)
                        * *ch as u128;
                    if trim >= data.len() as u128 {
                        continue;
                    }
                    data.drain(..trim as usize);
                    pts = self.target;
                }
                if self.sound.failed.load(Ordering::Acquire) {
                    return Ok(());
                }
                let block = audio::Block {
                    generation: self.generation,
                    pts,
                    data,
                };
                loop {
                    crossbeam_channel::select! {
                        recv(self.cancel) -> _ => return Ok(()),
                        recv(abort) -> _ => return Ok(()),
                        send(tx, block) -> r => {
                            if r.is_err() {
                                return Ok(());
                            }
                            break;
                        }
                        default(Duration::from_millis(25)) => {
                            if self.sound.failed.load(Ordering::Acquire)
                                || self.sound.generation.load(Ordering::Acquire) != self.generation
                            {
                                return Ok(());
                            }
                        }
                    }
                }
            }
            if packet.is_none() {
                return Ok(());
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
        let mut adaptive = Adaptive::default();
        let mut elapsed = Duration::ZERO;
        let mut bytes = 0;
        // Either queue draining can change the read-ahead limit. Buffer a
        // wake even if a packet drops between the full check and select.
        let (released, space) = bounded(1);
        let video_budget = Arc::new(Budget::new(released.clone()));
        let audio_budget = Arc::new(Budget::new(released));
        let adaptive_enabled = self.variants.len() > 1;
        let mut sampled = false;
        let mut errors = Recovery::default();
        live.begin(self.start, self.tracks.video, self.target);
        let mut wait_key = matches!(self.start, Start::Replay | Start::Drain);
        let mut started = false;
        let mut requested = -1;
        let stopped = || {
            self.sound.generation.load(Ordering::Acquire) != self.generation
                || !matches!(
                    abort.try_recv(),
                    Err(crossbeam_channel::TryRecvError::Empty)
                )
        };
        loop {
            if stopped() {
                return Ok(());
            }
            // Keep the original playlist active until a keyframe arrives on
            // the new one. Disabling it first can lose an entire HLS segment.
            let desired = self.drain.load(Ordering::Acquire);
            if desired != requested {
                if requested >= 0 {
                    source.select(self.tracks.video, self.tracks.audio, self.tracks.subtitle);
                }
                requested = desired;
                source.enable(requested);
            }
            let replaying = live.cursor < live.history.len();
            let start = (adaptive_enabled && !replaying).then(Instant::now);
            let mut pkt = match live.next(source) {
                Ok(Some(p)) => p,
                Ok(None) => break,
                Err(e) => {
                    if stopped() {
                        return Ok(());
                    }
                    self.recover(&mut errors, "input", e)?;
                    continue;
                }
            };
            errors.0 = 0;
            if started && pkt.key && pkt.stream() == requested {
                if replaying {
                    live.cursor -= 1;
                } else {
                    live.pending = Some(pkt);
                }
                break;
            }
            if pkt.stream() == self.tracks.video {
                if wait_key && !pkt.key {
                    continue;
                }
                wait_key = false;
                started = true;
            }
            // A long subtitle cue is concurrent with the video timeline.
            if pkt.stream() == self.tracks.subtitle {
                pkt.duration = 0;
            }
            // Exclude backpressure from the download estimate. Sample at
            // keyframes so fast links still produce regular observations.
            if let Some(start) = start {
                elapsed += start.elapsed();
                if pkt.stream() == self.tracks.video && pkt.key {
                    if sampled && bytes > 0 {
                        adaptive.observe(bytes, elapsed);
                        let buffered =
                            Duration::from_micros(video_budget.micros.load(Ordering::Relaxed));
                        if let Some(id) =
                            adaptive.choose(&self.variants, self.tracks.video, buffered)
                        {
                            self.notify(Message::Variant(id));
                        }
                    }
                    sampled = true;
                    elapsed = Duration::ZERO;
                    bytes = 0;
                }
                bytes += pkt.size as u64;
            }
            let (tx, budget, other) =
                if pkt.stream() == self.tracks.video || pkt.stream() == self.tracks.subtitle {
                    (
                        &video,
                        &video_budget,
                        (self.tracks.audio >= 0).then_some(audio_budget.as_ref()),
                    )
                } else if self.tracks.audio >= 0 && pkt.stream() == self.tracks.audio {
                    (&audio, &audio_budget, Some(video_budget.as_ref()))
                } else {
                    continue;
                };
            if self.live && !replaying {
                // Capture before backpressure, including the packet held when
                // cancellation arrives while a queue is full.
                live.retain(
                    &pkt,
                    self.tracks.video,
                    self.control.playhead.load(Ordering::Acquire),
                );
            }
            while budget.full(other, self.live) {
                crossbeam_channel::select! {
                    recv(self.cancel) -> _ => return Ok(()),
                    recv(abort) -> _ => return Ok(()),
                    recv(space) -> _ => (),
                }
            }
            let packet = Input::Packet(budget.queue(pkt));
            crossbeam_channel::select! {
                recv(self.cancel)->_=>return Ok(()),
                recv(abort)->_=>return Ok(()),
                send(tx,packet)->r=>if r.is_err() && std::ptr::eq(tx,&video){return Ok(())}
            }
        }
        crossbeam_channel::select! {
            recv(self.cancel) -> _ => (),
            recv(abort) -> _ => (),
            send(video,Input::Flush) -> _ => (),
        }
        Ok(())
    }
    fn run(
        &mut self,
        source: &mut Source,
        live: &mut LivePackets,
        cache: &mut Decoders,
    ) -> Result<()> {
        if self.sound.generation.load(Ordering::Acquire) != self.generation {
            return Ok(());
        }
        source.interrupt().set(false);
        // Pair with Player::restart/drop so clearing interrupt cannot reorder past the generation check.
        std::sync::atomic::fence(Ordering::SeqCst);
        if self.sound.generation.load(Ordering::SeqCst) != self.generation {
            return Ok(());
        }
        source.reset_io();
        let mut t = self.tracks;
        if self.audio.is_none() {
            t.audio = -1;
        }
        if self.external.is_some() {
            t.subtitle = -1
        }
        let (mut decoder, using_gpu) = match cache.video.take() {
            Some(mut cached)
                if self.external.is_none()
                    && cached.video == t.video
                    && cached.subtitle == t.subtitle
                    && same_device(&cached.device, &self.device) =>
            {
                cached.decoder.flush();
                (cached.decoder, cached.using_gpu)
            }
            _ => {
                let mut open = |device: Option<Arc<Device>>| {
                    if let Some(path) = &self.external {
                        source
                            .with_subtitles(t.video, path, device.clone())
                            .or_else(|e| {
                                self.notify(Message::Warning(format!("external subtitles: {e}")));
                                source.video(t.video, -1, device.clone())
                            })
                    } else if t.subtitle >= 0 {
                        source
                            .video(t.video, t.subtitle, device.clone())
                            .or_else(|error| {
                                let plain = source.video(t.video, -1, device)?;
                                self.notify(Message::Warning(format!(
                                    "could not open subtitle track {}: {error}",
                                    t.subtitle
                                )));
                                t.subtitle = -1;
                                Ok(plain)
                            })
                    } else {
                        source.video(t.video, -1, device)
                    }
                };
                match open(self.device.clone()) {
                    Ok(d) => (d, self.device.is_some()),
                    Err(e) if self.device.is_some() => {
                        let d = open(None).context("opening video decoder without GPU")?;
                        self.notify(Message::Warning(format!(
                            "video initialization failed with GPU, using software: {e}"
                        )));
                        (d, false)
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        self.tracks = t;
        source.select(t.video, t.audio, t.subtitle);
        if self.start == Start::Seek
            && let Err(e) = source.seek_video(&mut decoder, self.target)
        {
            if self.external.is_none()
                && self.sound.generation.load(Ordering::Acquire) != self.generation
            {
                cache.video = Some(CachedVideo {
                    video: t.video,
                    subtitle: t.subtitle,
                    device: self.device.clone(),
                    using_gpu,
                    decoder,
                });
                return Ok(());
            }
            return Err(e).context("seek");
        }
        let mut sound = if let Some((rate, ch, _)) = &self.audio
            && t.audio >= 0
        {
            match cache.audio.take() {
                Some(mut cached)
                    if cached.audio == t.audio
                        && cached.rate == *rate
                        && cached.channels == *ch =>
                {
                    cached.decoder.flush();
                    Some(cached.decoder)
                }
                _ => match source.audio(t.audio, *rate, *ch) {
                    Ok(a) => Some(a),
                    Err(e) => {
                        self.notify(Message::Warning(e.to_string()));
                        self.tracks.audio = -1;
                        source.select(t.video, -1, t.subtitle);
                        None
                    }
                },
            }
        } else {
            cache.audio = None;
            None
        };
        let (vtx, vrx) = bounded(512);
        let (atx, arx) = bounded(512);
        let (abort_tx, abort_rx) = bounded::<()>(0);
        let abort = std::sync::Mutex::new(Some(abort_tx));
        let trigger_abort = || {
            drop(abort.lock().unwrap().take());
        };
        let (video_ok, audio_ok) = std::thread::scope(|scope| {
            let vh = scope.spawn(|| match self.video(&mut decoder, vrx, &abort_rx) {
                Ok(()) => true,
                Err(e) => {
                    self.notify(if using_gpu && !is_invalid_data(&e) {
                        Message::RetrySoftware(format!("video: {e:#}"))
                    } else {
                        Message::Error(PlaybackError::Video(MediaError(e)))
                    });
                    trigger_abort();
                    false
                }
            });
            let ah = if let Some(sound) = sound.as_mut() {
                Some(scope.spawn(|| match self.audio(sound, arx, &abort_rx) {
                    Ok(()) => true,
                    Err(e) => {
                        self.notify(Message::Warning(format!("audio: {e:#}")));
                        false
                    }
                }))
            } else {
                drop(arx);
                None
            };
            if let Err(e) = self.demux(source, live, vtx, atx, &abort_rx) {
                if self.sound.generation.load(Ordering::Acquire) == self.generation {
                    self.notify(Message::Error(PlaybackError::Input(MediaError(e))));
                }
                trigger_abort();
            }
            let v_ok = vh.join().unwrap_or(false);
            let a_ok = ah.is_some_and(|h| h.join().unwrap_or(false));
            (v_ok, a_ok)
        });
        if video_ok && self.external.is_none() {
            cache.video = Some(CachedVideo {
                video: t.video,
                subtitle: t.subtitle,
                device: self.device.clone(),
                using_gpu,
                decoder,
            });
        }
        if audio_ok && let (Some((rate, ch, _)), Some(decoder)) = (&self.audio, sound) {
            cache.audio = Some(CachedAudio {
                audio: t.audio,
                rate: *rate,
                channels: *ch,
                decoder,
            });
        }
        Ok(())
    }
}

// Keep only the latest request. A single buffered notification covers any
// number of replacements, and channel disconnection signals worker shutdown.
pub(super) struct JobSender<T = Job> {
    pending: Arc<std::sync::Mutex<Option<T>>>,
    ready: Sender<()>,
}

struct JobReceiver<T> {
    pending: Arc<std::sync::Mutex<Option<T>>>,
    ready: Receiver<()>,
}

fn job_queue<T>() -> (JobSender<T>, JobReceiver<T>) {
    let (tx, rx) = bounded(1);
    let pending = Arc::new(std::sync::Mutex::new(None));
    (
        JobSender {
            pending: pending.clone(),
            ready: tx,
        },
        JobReceiver { pending, ready: rx },
    )
}

impl<T> JobSender<T> {
    pub(super) fn send(&self, job: T) -> std::result::Result<(), T> {
        let mut pending = self.pending.lock().unwrap();
        if let Err(crossbeam_channel::TrySendError::Disconnected(())) = self.ready.try_send(()) {
            return Err(job);
        }
        let old = pending.replace(job);
        drop(pending);
        // Superseded jobs may own a device. Release it outside the lock.
        drop(old);
        Ok(())
    }
}

impl<T> JobReceiver<T> {
    fn recv(&self) -> Option<T> {
        while self.ready.recv().is_ok() {
            // A replacement may have notified us again before we took the lock.
            if let Some(job) = self.pending.lock().unwrap().take() {
                return Some(job);
            }
        }
        None
    }
}

// Retain one demux owner across track changes. Scrubbing replaces the pending
// configuration without spawning a thread for every intermediate position.
pub(super) fn start(
    mut source: Source,
) -> std::result::Result<(JobSender, std::thread::JoinHandle<()>), Error> {
    let (tx, rx) = job_queue::<Job>();
    let thread = std::thread::Builder::new()
        .name("video-demux".into())
        .spawn(move || {
            let mut live = LivePackets::default();
            let mut cache = Decoders::default();
            while let Some(mut job) = rx.recv() {
                if let Err(e) = job.run(&mut source, &mut live, &mut cache)
                    && job.sound.generation.load(Ordering::Acquire) == job.generation
                {
                    job.notify(Message::Error(PlaybackError::Setup(MediaError(e))))
                }
            }
        })
        .map_err(Error::Spawn)?;
    Ok((tx, thread))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_ahead_is_bounded_when_one_track_is_starved() {
        let (released, space) = bounded(1);
        let a = Budget::new(released.clone());
        let v = Budget::new(released);
        a.micros.store(3_000_000, Ordering::Relaxed);
        assert!(a.full(None, false));
        assert!(!a.full(Some(&v), false));
        v.micros.store(300_000, Ordering::Relaxed);
        assert!(a.full(Some(&v), false));
        v.release(0, 100_000);
        v.release(0, 200_000);
        assert_eq!(space.try_recv(), Ok(()));
        assert!(space.is_empty());
        assert!(!a.full(Some(&v), false));
        a.micros.store(8_000_000, Ordering::Relaxed);
        assert!(a.full(Some(&v), false));
        a.micros.store(0, Ordering::Relaxed);
        a.bytes.store(32 * 1024 * 1024, Ordering::Relaxed);
        assert!(a.full(Some(&v), false));
        a.release(1, 0);
        assert_eq!(space.try_recv(), Ok(()));
        assert!(!a.full(Some(&v), false));
    }
    #[test]
    fn corrupt_data_recovery_is_bounded() {
        let mut state = Recovery::default();
        for n in 0..15 {
            assert_eq!(
                state.reject(videox_native::InvalidData.into()).unwrap(),
                n == 0
            );
        }
        let terminal = state.reject(videox_native::InvalidData.into()).unwrap_err();
        assert!(
            is_invalid_data(&terminal),
            "context-wrapped terminal InvalidData must stay classified as invalid data"
        );
        assert!(
            Recovery::default()
                .reject(anyhow::anyhow!("fatal"))
                .is_err()
        );
    }

    #[test]
    fn job_queue_delivers_last_request_before_disconnect() {
        let (tx, rx) = job_queue::<u32>();
        let worker = std::thread::spawn(move || {
            let mut last = None;
            while let Some(value) = rx.recv() {
                assert!(last.is_none_or(|previous| previous < value));
                last = Some(value);
            }
            last
        });
        for i in 0..1000 {
            tx.send(i).unwrap();
        }
        drop(tx);
        assert_eq!(worker.join().unwrap(), Some(999));
    }

    #[test]
    fn job_queue_is_bounded_and_detects_worker_exit() {
        let (tx, rx) = job_queue::<u32>();
        for i in 0..1_000 {
            assert_eq!(tx.send(i), Ok(()));
        }
        assert_eq!(rx.recv(), Some(999));
        drop(rx);
        assert_eq!(tx.send(1), Err(1));
    }
}

#[cfg(test)]
mod bounds_tests {
    use super::{pack_bounds, unpack_bounds};

    #[test]
    fn packs_subtitle_bounds_and_none() {
        assert_eq!(unpack_bounds(pack_bounds(None)), None);
        let b = unpack_bounds(pack_bounds(Some([0.25, 0.8, 0.5, 0.1]))).unwrap();
        for (got, want) in b.iter().zip([0.25, 0.8, 0.5, 0.1]) {
            assert!((got - want).abs() < 1e-3, "{got} vs {want}");
        }
        assert!(unpack_bounds(pack_bounds(Some([0.0, 0.0, 0.0, 0.0]))).is_some());
    }
}
