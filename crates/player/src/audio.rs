use super::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{
    AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering::*, fence,
};

const SEGMENTS: usize = 64;

pub(crate) struct Sound {
    pub playing: AtomicBool,
    pub volume: AtomicU32,
    pub speed: AtomicU32,
    pub generation: AtomicU64,
    pub epoch: Instant,
    clock_seq: AtomicU64,
    clock_valid: AtomicBool,
    clock_reset: AtomicBool,
    clock_gen: AtomicU64,
    seg_write: AtomicUsize,
    seg_wall: [AtomicI64; SEGMENTS],
    seg_media: [AtomicI64; SEGMENTS],
    seg_speed: [AtomicU32; SEGMENTS],
    until: AtomicI64,
    pub failed: AtomicBool,
}
impl Default for Sound {
    fn default() -> Self {
        Self {
            playing: false.into(),
            volume: 1f32.to_bits().into(),
            speed: 1f32.to_bits().into(),
            generation: 0.into(),
            epoch: Instant::now(),
            clock_seq: 0.into(),
            clock_valid: false.into(),
            clock_reset: true.into(),
            clock_gen: 0.into(),
            seg_write: 0.into(),
            seg_wall: std::array::from_fn(|_| 0.into()),
            seg_media: std::array::from_fn(|_| 0.into()),
            seg_speed: std::array::from_fn(|_| 1f32.to_bits().into()),
            until: 0.into(),
            failed: false.into(),
        }
    }
}
impl Sound {
    pub fn invalidate_clock(&self) {
        self.clock_reset.store(true, Release);
        self.clock_valid.store(false, SeqCst);
    }

    fn publish_clock(&self, generation: u64, media: i64, wall: i64, until: i64, speed: f32) {
        let seq = self.clock_seq.load(Relaxed);
        self.clock_seq.store(seq.wrapping_add(1), Relaxed);
        fence(Release);
        let count = if self.clock_reset.swap(false, AcqRel) {
            0
        } else {
            self.seg_write.load(Relaxed)
        };
        let slot = count % SEGMENTS;
        self.seg_wall[slot].store(wall, Relaxed);
        self.seg_media[slot].store(media, Relaxed);
        self.seg_speed[slot].store(speed.to_bits(), Relaxed);
        self.seg_write.store(count + 1, Relaxed);
        self.clock_gen.store(generation, Relaxed);
        self.until.store(until, Relaxed);
        self.clock_valid.store(true, SeqCst);
        self.clock_seq.store(seq.wrapping_add(2), Release);
    }

    /// Returns `(media_pts_us, active_speed)` for the audio currently playing at `t`.
    /// Each queued callback buffer forms a piecewise-linear segment so speed changes
    /// remain continuous across hardware output latency.
    pub fn clock(&self, t: Instant) -> Option<(i64, f64)> {
        if self.failed.load(Relaxed)
            || !self.playing.load(Acquire)
            || !self.clock_valid.load(Acquire)
        {
            return None;
        }
        let generation = self.generation.load(Acquire);
        let us = delta(t, self.epoch);
        for _ in 0..4 {
            let s1 = self.clock_seq.load(Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            if !self.playing.load(Acquire) || !self.clock_valid.load(Acquire) {
                return None;
            }
            let count = self.seg_write.load(Relaxed);
            if count == 0 {
                fence(Acquire);
                if self.clock_seq.load(Relaxed) != s1 {
                    continue;
                }
                return None;
            }
            let clock_gen = self.clock_gen.load(Relaxed);
            let until = self.until.load(Relaxed);
            let start_idx = count.saturating_sub(SEGMENTS);
            let (slot, w) = (start_idx..count).rev().find_map(|i| {
                let slot = i % SEGMENTS;
                let w = self.seg_wall[slot].load(Relaxed);
                (w <= us || i == start_idx).then_some((slot, w))
            })?;
            let m = self.seg_media[slot].load(Relaxed);
            let sp = f64::from(f32::from_bits(self.seg_speed[slot].load(Relaxed)));
            fence(Acquire);
            if self.clock_seq.load(Relaxed) != s1 {
                continue;
            }
            if clock_gen != generation
                || self.generation.load(Acquire) != generation
                || !self.playing.load(Acquire)
                || us >= until.saturating_add(150_000)
            {
                return None;
            }
            return Some((
                m.saturating_add(((us.saturating_sub(w)) as f64 * sp).round() as i64),
                sp,
            ));
        }
        None
    }

    pub fn time(&self, t: Instant) -> Option<i64> {
        self.clock(t).map(|(media, _)| media)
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
        let ch = channels.max(1) as usize;
        let (tx, rx) = bounded::<Block>(64);
        let mut current: Option<Block> = None;
        let mut at_frame = 0.0_f64;
        let error = clock.clone();
        let stream = dev.build_output_stream(
            cfg,
            move |dst: &mut [T], info| {
                let generation = clock.generation.load(Acquire);
                if current.as_ref().is_some_and(|b| b.generation != generation) {
                    current = None;
                    at_frame = 0.0;
                }
                if !clock.playing.load(Acquire) {
                    dst.fill(T::EQUILIBRIUM);
                    // Drop blocks from before a seek so the new generation can
                    // fill the queue while paused.
                    while current.is_none() {
                        let Ok(block) = rx.try_recv() else { break };
                        if block.generation == generation {
                            current = Some(block);
                            at_frame = 0.0;
                        }
                    }
                    return;
                }
                let ts = info.timestamp();
                let start = clock.epoch.elapsed() + ts.playback.duration_since(ts.callback);
                let start_us = start.as_micros() as i64;
                let frame_micros = |f: f64| ((f * 1_000_000.0) / rate.max(1) as f64).round() as i64;
                let volume = f32::from_bits(clock.volume.load(Relaxed));
                let speed = f64::from(f32::from_bits(clock.speed.load(Relaxed))).clamp(0.25, 4.0);
                let normal_speed = (speed - 1.0).abs() < 1e-4;
                let dst_frames = dst.len() / ch;
                let mut used_frames = 0;
                let mut first_pts = None;
                while used_frames < dst_frames {
                    if current.is_none() {
                        let Ok(block) = rx.try_recv() else { break };
                        if block.generation != generation {
                            continue;
                        }
                        if block.data.len() < ch {
                            continue;
                        }
                        current = Some(block);
                        if normal_speed {
                            at_frame = 0.0;
                        }
                    }
                    let b = current.as_ref().unwrap();
                    let block_frames = b.data.len() / ch;
                    if at_frame >= block_frames as f64 {
                        at_frame -= block_frames as f64;
                        current = None;
                        continue;
                    }
                    if used_frames == 0 {
                        first_pts = Some(b.pts.saturating_add(frame_micros(at_frame)));
                    }
                    if normal_speed {
                        let idx = at_frame as usize;
                        let take = (block_frames - idx).min(dst_frames - used_frames);
                        let src_off = idx * ch;
                        let dst_off = used_frames * ch;
                        for (out, sample) in dst[dst_off..dst_off + take * ch]
                            .iter_mut()
                            .zip(&b.data[src_off..src_off + take * ch])
                        {
                            *out = T::from_sample((*sample * volume).clamp(-1., 1.));
                        }
                        at_frame = (idx + take) as f64;
                        used_frames += take;
                        if idx + take >= block_frames {
                            current = None;
                            at_frame = 0.0;
                        }
                    } else {
                        let i0 = at_frame as usize;
                        let i1 = (i0 + 1).min(block_frames - 1);
                        let frac = (at_frame - i0 as f64) as f32;
                        let dst_off = used_frames * ch;
                        let s0 = i0 * ch;
                        let s1 = i1 * ch;
                        for c in 0..ch {
                            let sample = b.data[s0 + c] * (1.0 - frac) + b.data[s1 + c] * frac;
                            dst[dst_off + c] = T::from_sample((sample * volume).clamp(-1., 1.));
                        }
                        at_frame += speed;
                        used_frames += 1;
                        if at_frame >= block_frames as f64 {
                            at_frame -= block_frames as f64;
                            current = None;
                        }
                    }
                }
                dst[used_frames * ch..].fill(T::EQUILIBRIUM);
                if let Some(pts) = first_pts {
                    let until = start_us.saturating_add(frame_micros(used_frames as f64));
                    if clock.generation.load(Acquire) == generation && clock.playing.load(Acquire) {
                        clock.publish_clock(generation, pts, start_us, until, speed as f32);
                        // A seek or pause between checking state and the store
                        // above must not keep the old timeline. SeqCst pairs
                        // with Player::restart and Player::pause.
                        if clock.generation.load(SeqCst) != generation
                            || !clock.playing.load(SeqCst)
                        {
                            clock.invalidate_clock();
                        }
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_is_continuous_across_speed_segments() {
        let sound = Sound::default();
        sound.playing.store(true, Release);
        // Segment 0: wall [100ms, 120ms) at 1.0x -> media [0ms, 20ms)
        sound.publish_clock(0, 0, 100_000, 120_000, 1.0);
        // Segment 1: wall [120ms, 140ms) at 2.0x -> media [20ms, 60ms)
        sound.publish_clock(0, 20_000, 120_000, 140_000, 2.0);
        // Segment 2: wall [140ms, 160ms) at 0.25x -> media [60ms, 65ms)
        sound.publish_clock(0, 60_000, 140_000, 160_000, 0.25);

        let at = |ms: u64| sound.epoch + Duration::from_millis(ms);
        assert_eq!(sound.clock(at(90)), Some((-10_000, 1.0)));
        assert_eq!(sound.clock(at(110)), Some((10_000, 1.0)));
        assert_eq!(sound.clock(at(120)), Some((20_000, 2.0)));
        assert_eq!(sound.clock(at(130)), Some((40_000, 2.0)));
        assert_eq!(sound.clock(at(140)), Some((60_000, 0.25)));
        assert_eq!(sound.clock(at(160)), Some((65_000, 0.25)));
        // Past until + 150ms falls back to None.
        assert_eq!(sound.clock(at(311)), None);
    }

    #[test]
    fn clock_rejects_paused_or_stale_generation_and_updates_until_atomically() {
        let sound = Sound::default();
        let at = |ms: u64| sound.epoch + Duration::from_millis(ms);
        sound.generation.store(2, Release);
        sound.playing.store(true, Release);
        // Stale generation published during a concurrent seek must not leak.
        sound.publish_clock(1, 500_000, 100_000, 120_000, 1.0);
        assert_eq!(sound.clock(at(110)), None);
        // Current generation succeeds even far past an earlier until value.
        sound.invalidate_clock();
        sound.publish_clock(2, 10_000, 5_000_000, 5_020_000, 1.0);
        assert_eq!(sound.clock(at(5_010)), Some((20_000, 1.0)));
        // Pausing hides the clock immediately even before invalidation completes.
        sound.playing.store(false, Release);
        assert_eq!(sound.clock(at(5_010)), None);
    }
}
