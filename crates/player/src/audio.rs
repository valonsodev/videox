use super::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::*};

pub(crate) struct Sound {
    pub playing: AtomicBool,
    pub volume: AtomicU32,
    pub generation: AtomicU64,
    pub epoch: Instant,
    pub offset: AtomicI64,
    pub until: AtomicI64,
    pub failed: AtomicBool,
}
impl Default for Sound {
    fn default() -> Self {
        Self {
            playing: false.into(),
            volume: 1f32.to_bits().into(),
            generation: 0.into(),
            epoch: Instant::now(),
            offset: i64::MIN.into(),
            until: 0.into(),
            failed: false.into(),
        }
    }
}
impl Sound {
    pub fn time(&self, t: Instant) -> Option<i64> {
        let offset = self.offset.load(Acquire);
        if offset == i64::MIN || self.failed.load(Relaxed) {
            return None;
        }
        let us = delta(t, self.epoch);
        (us < self.until.load(Acquire) + 150_000).then(|| offset + us)
    }
}
pub(crate) struct Block {
    pub generation: u64,
    pub pts: i64,
    pub data: Vec<f32>,
}
pub(crate) struct Sink {
    pub tx: Sender<Block>,
    pub rate: u32,
    pub channels: u16,
    _stream: cpal::Stream,
}
impl Sink {
    pub fn open(clock: Arc<Sound>) -> Result<Self> {
        let dev = cpal::default_host()
            .default_output_device()
            .context("no audio output")?;
        let default = dev.default_output_config()?;
        let cfg = default.config();
        use cpal::SampleFormat;
        match default.sample_format() {
            SampleFormat::F32 => Self::build::<f32>(dev, cfg, clock),
            SampleFormat::F64 => Self::build::<f64>(dev, cfg, clock),
            SampleFormat::I16 => Self::build::<i16>(dev, cfg, clock),
            SampleFormat::I24 => Self::build::<cpal::I24>(dev, cfg, clock),
            SampleFormat::I32 => Self::build::<i32>(dev, cfg, clock),
            SampleFormat::U16 => Self::build::<u16>(dev, cfg, clock),
            SampleFormat::U8 => Self::build::<u8>(dev, cfg, clock),
            other => anyhow::bail!("unsupported audio output format {other}"),
        }
    }

    fn build<T: cpal::SizedSample + cpal::FromSample<f32>>(
        dev: cpal::Device,
        cfg: cpal::StreamConfig,
        clock: Arc<Sound>,
    ) -> Result<Self> {
        let (rate, channels) = (cfg.sample_rate, cfg.channels);
        let (tx, rx) = bounded::<Block>(64);
        let mut current: Option<Block> = None;
        let mut at = 0;
        let error = clock.clone();
        let stream = dev.build_output_stream(
            cfg,
            move |dst: &mut [T], info| {
                dst.fill(T::EQUILIBRIUM);
                let generation = clock.generation.load(Acquire);
                if current.as_ref().is_some_and(|b| b.generation != generation) {
                    current = None
                }
                if !clock.playing.load(Acquire) {
                    // Drop blocks from before a seek so the new generation can
                    // fill the queue while paused.
                    while current.is_none() {
                        let Ok(block) = rx.try_recv() else { break };
                        if block.generation == generation {
                            current = Some(block);
                            at = 0;
                        }
                    }
                    return;
                }
                let ts = info.timestamp();
                let start = clock.epoch.elapsed() + ts.playback.duration_since(ts.callback);
                let micros = |n: usize| (n as i64 * 1_000_000) / (channels as i64 * rate as i64);
                let volume = f32::from_bits(clock.volume.load(Relaxed));
                let mut used = 0;
                while used < dst.len() {
                    if current.is_none() {
                        let Ok(block) = rx.try_recv() else { break };
                        if block.generation != generation {
                            continue;
                        }
                        current = Some(block);
                        at = 0;
                    }
                    let b = current.as_ref().unwrap();
                    let take = (b.data.len() - at).min(dst.len() - used);
                    if used == 0 {
                        clock
                            .offset
                            .store(b.pts + micros(at) - start.as_micros() as i64, SeqCst);
                        // A seek or pause between loading generation and the
                        // store above must not keep the old timeline. SeqCst
                        // pairs with Player::restart and Player::pause.
                        if clock.generation.load(SeqCst) != generation
                            || !clock.playing.load(SeqCst)
                        {
                            clock.offset.store(i64::MIN, SeqCst);
                        }
                    }
                    for (out, sample) in dst[used..used + take]
                        .iter_mut()
                        .zip(&b.data[at..at + take])
                    {
                        *out = T::from_sample((*sample * volume).clamp(-1., 1.))
                    }
                    at += take;
                    used += take;
                    if at == b.data.len() {
                        current = None
                    }
                }
                if used > 0 {
                    clock
                        .until
                        .store(start.as_micros() as i64 + micros(used), Release)
                }
            },
            move |e| match e.kind() {
                cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied => (),
                _ => error.failed.store(true, Release),
            },
            None,
        )?;
        stream.play()?;
        Ok(Self {
            tx,
            rate,
            channels,
            _stream: stream,
        })
    }
}
