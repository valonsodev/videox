use super::*;
use wgpu_video_native::{Decoder, Packet};

// A permit travels with the compressed packet and returns its budget
// even when a seek discards an entire channel.
#[derive(Default)]
struct Budget {
    bytes: AtomicU64,
    micros: AtomicU64,
}
struct Queued {
    packet: Packet,
    budget: Arc<Budget>,
}
impl Drop for Queued {
    fn drop(&mut self) {
        self.budget
            .bytes
            .fetch_sub(self.packet.size as u64, Ordering::Relaxed);
        self.budget
            .micros
            .fetch_sub(self.packet.duration.max(0) as u64, Ordering::Relaxed);
    }
}
impl Budget {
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
        let starved = other.is_some_and(|b| b.micros.load(Ordering::Relaxed) < 250_000);
        let limit = match (live, starved) {
            (true, false) => 1_500_000,
            (false, true) => 8_000_000,
            _ => 3_000_000,
        };
        self.bytes.load(Ordering::Relaxed) >= 32 * 1024 * 1024
            || self.micros.load(Ordering::Relaxed) >= limit
    }
}

#[derive(Default)]
pub(super) struct Control {
    pub delay: AtomicI64,
    pub size: AtomicU64,
    pub playhead: AtomicI64,
    pub skipped: AtomicU64,
}

// FFmpeg can reject a single damaged access unit and decode the next
// packet normally. Bound the retry loop even when draining at EOF.
#[derive(Default)]
struct Recovery(u8);
impl Recovery {
    fn reject(&mut self, e: anyhow::Error) -> Result<bool> {
        if !e.is::<wgpu_video_native::InvalidData>() {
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
        let key = |p: &Packet| p.stream == video && p.key;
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
        if packet.stream == video
            && packet.key
            && let Some(index) = self.history.iter().rposition(|p| {
                p.stream == video && p.key && p.pts.is_some_and(|pts| pts <= playhead)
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
    pub tracks: Selection,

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
    Error(String),
    RetrySoftware(String),
    Variant(i32),
    End,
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

    fn video(&self, mut decoder: Decoder, rx: Receiver<Input>) -> Result<()> {
        let mut errors = Recovery::default();
        loop {
            let mut packet = crossbeam_channel::select! {
                recv(self.cancel)->_=>return Ok(()),
                recv(rx)->p=>match p {
                    Ok(Input::Packet(packet)) => Some(packet),
                    Ok(Input::Flush) => None,
                    Err(_) => return Ok(()),
                }
            };
            if let Err(e) = decoder.send(packet.as_mut().map(|q| &mut q.packet)) {
                self.recover(&mut errors, "video", e)?;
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
                crossbeam_channel::select! {
                    recv(self.cancel)->_=>return Ok(()),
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
    fn audio(&self, mut decoder: Decoder, rx: Receiver<Input>) -> Result<()> {
        let mut errors = Recovery::default();
        let (rate, ch, tx) = self.audio.as_ref().unwrap();
        loop {
            let mut packet = crossbeam_channel::select! {
                recv(self.cancel)->_=>return Ok(()),
                recv(rx)->p=>match p {
                    Ok(Input::Packet(packet)) => Some(packet),
                    _ => None,
                }
            };
            if let Err(e) = decoder.send(packet.as_mut().map(|q| &mut q.packet)) {
                self.recover(&mut errors, "audio", e)?;
                continue;
            }
            loop {
                let _pts = match decoder.receive() {
                    Ok(Some(pts)) => pts,
                    Ok(None) => break,
                    Err(e) => {
                        self.recover(&mut errors, "audio", e)?;
                        continue;
                    }
                };
                let (mut pts, mut data) = match decoder.audio() {
                    Ok(block) => block,
                    Err(e) => {
                        self.recover(&mut errors, "audio", e)?;
                        continue;
                    }
                };
                errors.0 = 0;
                if pts < self.target {
                    let trim =
                        ((self.target - pts) as u128 * *rate as u128 / 1_000_000) * *ch as u128;
                    if trim >= data.len() as u128 {
                        continue;
                    }
                    data.drain(..trim as usize);
                    pts = self.target;
                }
                if self.sound.failed.load(Ordering::Acquire) {
                    return Ok(());
                }
                let mut block = audio::Block {
                    generation: self.generation,
                    pts,
                    data,
                };
                loop {
                    match tx.send_timeout(block, Duration::from_millis(25)) {
                        Ok(()) => break,
                        Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => return Ok(()),
                        Err(crossbeam_channel::SendTimeoutError::Timeout(b)) => {
                            if self.sound.failed.load(Ordering::Acquire)
                                || self.sound.generation.load(Ordering::Acquire) != self.generation
                            {
                                return Ok(());
                            }
                            block = b;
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
    ) -> Result<()> {
        let mut adaptive = Adaptive::default();
        let mut elapsed = Duration::ZERO;
        let mut bytes = 0;
        let (video_budget, audio_budget) = (Arc::<Budget>::default(), Arc::<Budget>::default());
        let mut sampled = false;
        let mut errors = Recovery::default();
        live.begin(self.start, self.tracks.video, self.target);
        let mut wait_key = matches!(self.start, Start::Replay | Start::Drain);
        let mut started = false;
        let mut requested = -1;
        loop {
            if self.sound.generation.load(Ordering::Acquire) != self.generation {
                return Ok(());
            }
            // Keep the original playlist active until a keyframe arrives on
            // the new one. Disabling it first can lose an entire HLS segment.
            let desired = self.drain.load(Ordering::Acquire);
            if desired != requested {
                if requested >= 0 {
                    source.select(
                        self.tracks.video,
                        self.tracks.audio,
                        if self.external.is_some() {
                            -1
                        } else {
                            self.tracks.subtitle
                        },
                    );
                }
                requested = desired;
                source.enable(requested);
            }
            let start = Instant::now();
            let replaying = live.cursor < live.history.len();
            let mut pkt = match live.next(source) {
                Ok(Some(p)) => p,
                Ok(None) => break,
                Err(e) => {
                    self.recover(&mut errors, "input", e)?;
                    continue;
                }
            };
            errors.0 = 0;
            if started && pkt.key && pkt.stream == requested {
                if replaying {
                    live.cursor -= 1;
                } else {
                    live.pending = Some(pkt);
                }
                break;
            }
            if pkt.stream == self.tracks.video {
                if wait_key && !pkt.key {
                    continue;
                }
                wait_key = false;
                started = true;
            }
            // A long subtitle cue is concurrent with the video timeline.
            if pkt.stream == self.tracks.subtitle {
                pkt.duration = 0;
            }
            // Exclude backpressure from the download estimate. Sample at
            // keyframes so fast links still produce regular observations.
            elapsed += start.elapsed();
            if !replaying && self.variants.len() > 1 && pkt.stream == self.tracks.video && pkt.key {
                if sampled && bytes > 0 {
                    adaptive.observe(bytes, elapsed);
                    let buffered =
                        Duration::from_micros(video_budget.micros.load(Ordering::Relaxed));
                    if let Some(id) = adaptive.choose(&self.variants, self.tracks.video, buffered) {
                        self.notify(Message::Variant(id));
                    }
                }
                sampled = true;
                elapsed = Duration::ZERO;
                bytes = 0;
            }
            if !replaying {
                bytes += pkt.size as u64;
            }
            let (tx, budget, other) = if pkt.stream == self.tracks.video
                || (self.external.is_none() && pkt.stream == self.tracks.subtitle)
            {
                (
                    &video,
                    &video_budget,
                    (self.audio.is_some() && self.tracks.audio >= 0)
                        .then_some(audio_budget.as_ref()),
                )
            } else if pkt.stream == self.tracks.audio {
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
                if self.cancel.recv_timeout(Duration::from_millis(5))
                    != Err(crossbeam_channel::RecvTimeoutError::Timeout)
                {
                    return Ok(());
                }
            }
            let packet = Input::Packet(budget.queue(pkt));
            crossbeam_channel::select! {
                recv(self.cancel)->_=>return Ok(()),
                send(tx,packet)->r=>if r.is_err() && std::ptr::eq(tx,&video){return Ok(())}
            }
        }
        crossbeam_channel::select! {
            recv(self.cancel) -> _ => (),
            send(video,Input::Flush) -> _ => (),
        }
        Ok(())
    }
    fn run(&self, source: &mut Source, live: &mut LivePackets) -> Result<()> {
        if self.sound.generation.load(Ordering::Acquire) != self.generation {
            return Ok(());
        }
        source.interrupt().set(false);
        if self.sound.generation.load(Ordering::Acquire) != self.generation {
            return Ok(());
        }
        let mut t = self.tracks;
        if self.external.is_some() {
            t.subtitle = -1
        }
        source.select(t.video, t.audio, t.subtitle);
        let open = |device: Option<Arc<Device>>| {
            if let Some(path) = &self.external {
                source
                    .with_subtitles(t.video, path, device.clone())
                    .or_else(|e| {
                        self.notify(Message::Warning(format!("external subtitles: {e}")));
                        source.video(t.video, -1, device.clone())
                    })
            } else {
                source.video(t.video, t.subtitle, device)
            }
        };
        let (mut decoder, using_gpu) = match open(self.device.clone()) {
            Ok(d) => (d, self.device.is_some()),
            Err(e) if self.device.is_some() => {
                let d = open(None).context("opening video decoder without GPU")?;
                self.notify(Message::Warning(format!(
                    "video initialization failed with GPU, using software: {e}"
                )));
                (d, false)
            }
            Err(e) => return Err(e),
        };
        if self.start == Start::Seek {
            source
                .seek_video(&mut decoder, self.target)
                .context("seek")?;
        }
        let sound = if let Some((rate, ch, _)) = &self.audio
            && t.audio >= 0
        {
            match source.audio(t.audio, *rate, *ch) {
                Ok(a) => Some(a),
                Err(e) => {
                    self.notify(Message::Warning(e.to_string()));
                    None
                }
            }
        } else {
            None
        };
        let (vtx, vrx) = bounded(512);
        let (atx, arx) = bounded(512);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                if let Err(e) = self.video(decoder, vrx) {
                    let detail = format!("video: {e:#}");
                    self.notify(if using_gpu && !e.is::<wgpu_video_native::InvalidData>() {
                        Message::RetrySoftware(detail)
                    } else {
                        Message::Error(detail)
                    });
                }
            });
            if let Some(sound) = sound {
                scope.spawn(move || {
                    if let Err(e) = self.audio(sound, arx) {
                        self.notify(Message::Warning(format!("audio: {e:#}")))
                    }
                });
            } else {
                drop(arx)
            }
            if let Err(e) = self.demux(source, live, vtx, atx) {
                self.notify(Message::Error(format!("input: {e:#}")));
            }
            Ok(())
        })
    }
}

// Retain one demux owner across track changes. Scrubbing replaces the pending
// configuration without spawning a thread for every intermediate position.
pub(super) fn start(mut source: Source) -> (Sender<Job>, std::thread::JoinHandle<()>) {
    let (tx, rx) = crossbeam_channel::unbounded::<Job>();
    let thread = std::thread::spawn(move || {
        let mut live = LivePackets::default();
        while let Ok(mut job) = rx.recv() {
            if let Some(newest) = rx.try_iter().last() {
                job = newest
            }
            if let Err(e) = job.run(&mut source, &mut live) {
                job.notify(Message::Error(format!("{e:#}")))
            }
        }
    });
    (tx, thread)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_ahead_is_bounded_when_one_track_is_starved() {
        let a = Budget::default();
        let v = Budget::default();
        a.micros.store(3_000_000, Ordering::Relaxed);
        assert!(a.full(None, false));
        assert!(!a.full(Some(&v), false));
        v.micros.store(300_000, Ordering::Relaxed);
        assert!(a.full(Some(&v), false));
        v.micros.store(0, Ordering::Relaxed);
        a.micros.store(8_000_000, Ordering::Relaxed);
        assert!(a.full(Some(&v), false));
        a.micros.store(0, Ordering::Relaxed);
        a.bytes.store(32 * 1024 * 1024, Ordering::Relaxed);
        assert!(a.full(Some(&v), false));
    }
    #[test]
    fn corrupt_data_recovery_is_bounded() {
        let mut state = Recovery::default();
        for n in 0..15 {
            assert_eq!(
                state.reject(wgpu_video_native::InvalidData.into()).unwrap(),
                n == 0
            );
        }
        assert!(state.reject(wgpu_video_native::InvalidData.into()).is_err());
        assert!(
            Recovery::default()
                .reject(anyhow::anyhow!("fatal"))
                .is_err()
        );
    }
}
