//! The default audio output and the playback clock it drives.

use anyhow::{Context, Result};
use cpal::{
    Sample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering::*, fence},
    },
    time::Instant,
};
use videox_core::delta;

const SEGMENTS: usize = 64;
/// Decoded blocks waiting for the device, about 1.4 s of 1024-sample AAC frames.
const QUEUED_BLOCKS: usize = 64;

/// Playback state shared between the player, the decoder and the real-time
/// audio callback.
pub(crate) struct Sound {
    pub playing: AtomicBool,
    /// Identifies the current pipeline. Anything tagged with another one is stale.
    pub generation: AtomicU64,
    /// Set when the device was lost.
    pub failed: AtomicBool,
    volume: AtomicU32,
    speed: AtomicU32,
    epoch: Instant,
    // A seqlock around the segments below, written only by the audio callback.
    clock_seq: AtomicU64,
    clock_valid: AtomicBool,
    clock_reset: AtomicBool,
    clock_gen: AtomicU64,
    seg_write: AtomicUsize,
    seg_wall: [AtomicI64; SEGMENTS],
    seg_media: [AtomicI64; SEGMENTS],
    seg_speed: [AtomicU32; SEGMENTS],
    until: AtomicI64,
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
    /// Output volume in `0.0..=1.0`.
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Relaxed))
    }
    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume.to_bits(), Relaxed);
    }
    pub fn set_speed(&self, speed: f64) {
        self.speed.store((speed as f32).to_bits(), Release);
    }
    fn speed(&self) -> f64 {
        f64::from(f32::from_bits(self.speed.load(Relaxed))).clamp(0.25, 4.0)
    }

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
/// Decoded samples on their way to the device.
pub(crate) struct Block {
    pub generation: u64,
    /// Media time of the first sample in microseconds.
    pub pts: i64,
    /// Interleaved samples.
    pub data: Vec<f32>,
}

/// The decoder's end of an open audio output.
#[derive(Clone)]
pub(crate) struct Feed {
    pub rate: u32,
    pub channels: u16,
    pub blocks: Sender<Block>,
    spent: Receiver<Vec<f32>>,
}

impl Feed {
    /// A buffer to decode into, reusing one that already played.
    pub fn buffer(&self) -> Vec<f32> {
        self.spent.try_recv().unwrap_or_default()
    }
}

/// An open output stream. Dropping it stops the sound.
pub(crate) struct Sink {
    pub feed: Feed,
    _stream: cpal::Stream,
}

impl Sink {
    pub fn open(sound: Arc<Sound>) -> Result<Self> {
        let device = cpal::default_host()
            .default_output_device()
            .context("no audio output")?;
        let default = device.default_output_config()?;
        let config = default.config();
        use cpal::SampleFormat;
        match default.sample_format() {
            SampleFormat::F32 => Self::build::<f32>(device, config, sound),
            SampleFormat::F64 => Self::build::<f64>(device, config, sound),
            SampleFormat::I16 => Self::build::<i16>(device, config, sound),
            SampleFormat::I24 => Self::build::<cpal::I24>(device, config, sound),
            SampleFormat::I32 => Self::build::<i32>(device, config, sound),
            SampleFormat::U16 => Self::build::<u16>(device, config, sound),
            SampleFormat::U8 => Self::build::<u8>(device, config, sound),
            other => anyhow::bail!("unsupported audio output format {other}"),
        }
    }

    fn build<T: cpal::SizedSample + cpal::FromSample<f32>>(
        device: cpal::Device,
        config: cpal::StreamConfig,
        sound: Arc<Sound>,
    ) -> Result<Self> {
        let (rate, channels) = (config.sample_rate, config.channels);
        let (mut mixer, feed) = Mixer::new(rate, channels);
        let on_error = sound.clone();
        let stream = device.build_output_stream(
            config,
            move |out: &mut [T], info| {
                let time = info.timestamp();
                let latency = time.playback.duration_since(time.callback);
                let start = (sound.epoch.elapsed() + latency).as_micros() as i64;
                play(&sound, &mut mixer, out, start);
            },
            move |e| match e.kind() {
                cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied => (),
                _ => on_error.failed.store(true, Release),
            },
            None,
        )?;
        stream.play()?;
        Ok(Self {
            feed,
            _stream: stream,
        })
    }
}

/// Fill one device buffer that becomes audible at `start` and move the clock.
fn play<T: Sample + cpal::FromSample<f32>>(
    sound: &Sound,
    mixer: &mut Mixer,
    out: &mut [T],
    start: i64,
) {
    let generation = sound.generation.load(Acquire);
    if !sound.playing.load(Acquire) {
        out.fill(T::EQUILIBRIUM);
        // Drop blocks from before a seek so the new generation can fill the
        // queue while paused.
        mixer.load(generation);
        return;
    }
    let speed = sound.speed();
    let Some(mixed) = mixer.fill(out, generation, speed, sound.volume()) else {
        return;
    };
    if sound.generation.load(Acquire) == generation && sound.playing.load(Acquire) {
        let until = start.saturating_add(mixed.micros);
        sound.publish_clock(generation, mixed.pts, start, until, speed as f32);
        // A seek or pause between checking state and the store above must not
        // keep the old timeline. SeqCst pairs with Player::restart and pause.
        if sound.generation.load(SeqCst) != generation || !sound.playing.load(SeqCst) {
            sound.invalidate_clock();
        }
    }
}

/// Media time of the first sample written, and the wall time all of them take.
#[derive(Debug, PartialEq)]
struct Mixed {
    pts: i64,
    micros: i64,
}

/// Turns queued blocks into device buffers at any speed.
///
/// Runs on the real-time audio thread, so it never blocks and never touches the
/// allocator. Spent buffers go back to the decoder.
struct Mixer {
    rate: f64,
    channels: usize,
    blocks: Receiver<Block>,
    spent: Sender<Vec<f32>>,
    current: Option<Block>,
    /// Position inside the current block, in frames.
    at: f64,
}

impl Mixer {
    fn new(rate: u32, channels: u16) -> (Self, Feed) {
        let (blocks, queued) = bounded(QUEUED_BLOCKS);
        // Room for every queued block, the current one and one being decoded.
        let (spent, reusable) = bounded(QUEUED_BLOCKS + 2);
        let mixer = Self {
            rate: f64::from(rate.max(1)),
            channels: usize::from(channels.max(1)),
            blocks: queued,
            spent,
            current: None,
            at: 0.0,
        };
        let feed = Feed {
            rate,
            channels,
            blocks,
            spent: reusable,
        };
        (mixer, feed)
    }

    fn recycle(&self, block: Block) {
        let _ = self.spent.try_send(block.data);
    }

    fn finish_block(&mut self) {
        if let Some(block) = self.current.take() {
            self.recycle(block);
        }
    }

    /// Make sure a block of this generation is current, discarding stale ones.
    /// Returns its length in frames, or `None` when the queue ran dry.
    fn load(&mut self, generation: u64) -> Option<usize> {
        if self
            .current
            .as_ref()
            .is_some_and(|b| b.generation != generation)
        {
            self.finish_block();
            self.at = 0.0;
        }
        while self.current.is_none() {
            let block = self.blocks.try_recv().ok()?;
            if block.generation == generation && block.data.len() >= self.channels {
                self.current = Some(block);
            } else {
                self.recycle(block);
            }
        }
        self.current.as_ref().map(|b| b.data.len() / self.channels)
    }

    fn micros(&self, frames: f64) -> i64 {
        (frames * 1_000_000.0 / self.rate).round() as i64
    }

    /// Fill `out`, padding with silence when the queue runs dry. Returns `None`
    /// if there was nothing to play.
    fn fill<T: Sample + cpal::FromSample<f32>>(
        &mut self,
        out: &mut [T],
        generation: u64,
        speed: f64,
        volume: f32,
    ) -> Option<Mixed> {
        let channels = self.channels;
        let normal_speed = (speed - 1.0).abs() < 1e-4;
        let gain = |sample: f32| T::from_sample((sample * volume).clamp(-1., 1.));
        let wanted = out.len() / channels;
        let mut written = 0;
        let mut first = None;
        while written < wanted {
            let Some(frames) = self.load(generation) else {
                break;
            };
            if normal_speed {
                // Drop the fraction left over from another speed.
                self.at = self.at.trunc();
            }
            if self.at >= frames as f64 {
                self.at -= frames as f64;
                self.finish_block();
                continue;
            }
            let Some(block) = &self.current else { break };
            first.get_or_insert_with(|| block.pts.saturating_add(self.micros(self.at)));
            let from = self.at as usize;
            if normal_speed {
                let take = (frames - from).min(wanted - written);
                let source = &block.data[from * channels..][..take * channels];
                for (out, &sample) in out[written * channels..].iter_mut().zip(source) {
                    *out = gain(sample);
                }
                self.at += take as f64;
                written += take;
            } else {
                let next = (from + 1).min(frames - 1);
                let blend = (self.at - from as f64) as f32;
                let out = &mut out[written * channels..][..channels];
                for (c, out) in out.iter_mut().enumerate() {
                    let [a, b] = [from, next].map(|frame| block.data[frame * channels + c]);
                    *out = gain(a * (1.0 - blend) + b * blend);
                }
                self.at += speed;
                written += 1;
            }
        }
        out[written * channels..].fill(T::EQUILIBRIUM);
        Some(Mixed {
            pts: first?,
            micros: self.micros(written as f64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 1 kHz mono, so a frame lasts one millisecond.
    fn mixer() -> (Mixer, Feed) {
        Mixer::new(1_000, 1)
    }
    fn send(feed: &Feed, generation: u64, pts: i64, data: &[f32]) {
        let mut buffer = feed.buffer();
        buffer.clear();
        buffer.extend_from_slice(data);
        let block = Block {
            generation,
            pts,
            data: buffer,
        };
        assert!(feed.blocks.try_send(block).is_ok());
    }

    #[test]
    fn mixer_joins_blocks_and_pads_with_silence() {
        let (mut mixer, feed) = mixer();
        send(&feed, 1, 5_000, &[0.1, 0.2]);
        send(&feed, 1, 7_000, &[0.3]);
        let mut out = [9.0_f32; 5];
        let mixed = mixer.fill(&mut out, 1, 1.0, 1.0);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.0, 0.0]);
        // Silence is not media, so it does not extend the clock.
        assert_eq!(
            mixed,
            Some(Mixed {
                pts: 5_000,
                micros: 3_000
            })
        );
        assert_eq!(mixer.fill(&mut out, 1, 1.0, 1.0), None);
        assert_eq!(out, [0.0; 5]);
    }

    #[test]
    fn mixer_resumes_inside_a_block() {
        let (mut mixer, feed) = mixer();
        send(&feed, 1, 0, &[0.1, 0.2, 0.3]);
        let mut out = [0.0_f32; 2];
        mixer.fill(&mut out, 1, 1.0, 0.5);
        assert_eq!(out, [0.05, 0.1]);
        let mixed = mixer.fill(&mut out, 1, 1.0, 1.0).unwrap();
        assert_eq!((out, mixed.pts, mixed.micros), ([0.3, 0.0], 2_000, 1_000));
    }

    #[test]
    fn mixer_changes_speed() {
        let (mut mixer, feed) = mixer();
        send(&feed, 1, 0, &[0.0, 0.1, 0.2, 0.3]);
        send(&feed, 1, 4_000, &[0.4, 0.5, 0.6, 0.7]);
        let mut out = [0.0_f32; 3];
        mixer.fill(&mut out, 1, 2.0, 1.0);
        assert_eq!(out, [0.0, 0.2, 0.4]);
        let mixed = mixer.fill(&mut out[..2], 1, 0.5, 1.0).unwrap();
        assert_eq!(mixed.pts, 6_000);
        assert_eq!(out[0], 0.6);
        assert!((out[1] - 0.65).abs() < 1e-6);
    }

    #[test]
    fn mixer_discards_other_generations_and_reuses_buffers() {
        let (mut mixer, feed) = mixer();
        send(&feed, 1, 0, &[0.1; 4]);
        let mut out = [0.0_f32; 2];
        mixer.fill(&mut out, 1, 1.0, 1.0);
        send(&feed, 1, 4_000, &[0.2; 4]);
        send(&feed, 2, 9_000, &[]);
        send(&feed, 2, 9_000, &[0.3; 4]);
        let mixed = mixer.fill(&mut out, 2, 1.0, 1.0).unwrap();
        assert_eq!((out, mixed.pts), ([0.3; 2], 9_000));
        let reused = std::iter::from_fn(|| feed.spent.try_recv().ok());
        assert_eq!(reused.filter(|b| b.capacity() >= 4).count(), 2);
    }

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
