//! Typed decoders over one private FFmpeg codec owner.
//!
//! [`VideoDecoder`] renders pictures, accepts subtitle packets, and seeks with
//! subtitle preroll. [`AudioDecoder`] yields interleaved `f32` samples.
//! [`ThumbnailVideo`] renders a held picture while keeping a lookahead picture
//! decoded. All three share the private `Codec`.
//!
//! Subtitles have no decoder of their own because `libass` and bitmap cues are
//! composited by the video decoder that owns the renderer. Route embedded
//! subtitle packets to [`VideoDecoder::send_subtitle`].
//!
//! The shared implementation and the removed generic decoder are not public.
//!
//! ```compile_fail,E0432
//! use wgpu_video_native::Decoder;
//! ```
//!
//! ```compile_fail,E0603
//! let _ = std::mem::size_of::<wgpu_video_native::decoder::Codec>();
//! ```
//!
//! Audio decoders cannot render, seek with a video decoder, or accept subtitles.
//!
//! ```compile_fail,E0599
//! fn render(audio: &mut wgpu_video_native::AudioDecoder) {
//!     let _ = audio.render(false, 0);
//! }
//! ```
//!
//! ```compile_fail,E0308
//! fn seek(source: &mut wgpu_video_native::Source, audio: &mut wgpu_video_native::AudioDecoder) {
//!     let _ = source.seek_video(audio, 0);
//! }
//! ```
//!
//! ```compile_fail,E0599
//! fn subtitle(audio: &mut wgpu_video_native::AudioDecoder, packet: &wgpu_video_native::Packet) {
//!     let _ = audio.send_subtitle(packet);
//! }
//! ```
//!
//! Video and thumbnail decoders never yield audio samples.
//!
//! ```compile_fail,E0308
//! fn samples(video: &mut wgpu_video_native::VideoDecoder) {
//!     let _: Option<(i64, Vec<f32>)> = video.receive().unwrap();
//! }
//! ```
//!
//! ```compile_fail,E0599
//! fn samples(video: &mut wgpu_video_native::VideoDecoder) {
//!     let _ = video.audio();
//! }
//! ```
//!
//! ```compile_fail,E0308
//! fn seek(source: &mut wgpu_video_native::Source, thumb: &mut wgpu_video_native::ThumbnailVideo) {
//!     let _ = source.seek_video(thumb, 0);
//! }
//! ```
//!
//! Constructors return the typed decoder for their media kind.
//!
//! ```compile_fail,E0308
//! fn open(source: &wgpu_video_native::Source) {
//!     let _: wgpu_video_native::VideoDecoder = source.audio(1, 48_000, 2).unwrap();
//! }
//! ```
//!
//! ```compile_fail,E0308
//! fn open(source: &wgpu_video_native::Source) {
//!     let _: wgpu_video_native::AudioDecoder = source.video(0, -1, None).unwrap();
//! }
//! ```

use crate::ffi::{self, NativeDecoder, NativeSlot, Output};
use crate::metadata::{self, DecoderKind, Kind, SourceColor};
use crate::packet::{AvPacket, Origin, Packet};
use crate::platform::{SlotPool, SlotSpec, validate_output_extent};
use crate::{Device, Source, check, validate_size};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::c_int,
    ptr::{self, NonNull},
    sync::{Arc, Weak},
};

struct Slot {
    raw: *mut NativeSlot,
    device: Arc<Device>,
}
impl Slot {
    fn empty(device: Arc<Device>) -> Self {
        Self {
            raw: ptr::null_mut(),
            device,
        }
    }
}
// SAFETY: A `Slot` is uniquely owned by one `GpuFrame` or stored in the `SlotPool`.
// `video_slot_free` is thread-safe on all backends (libplacebo Vulkan locks,
// COM `Release` on D3D11/D3D12, `CFRelease` on Metal), and `self.device` keeps the
// native device alive until after `Slot::drop`.
unsafe impl Send for Slot {}
// SAFETY: No `&Slot` operation reads, mutates, or dereferences `self.raw`; `self.raw`
// is only touched under exclusive `&mut self` (during render reuse or `Drop`).
unsafe impl Sync for Slot {}
impl Drop for Slot {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.device` is alive until after `Drop::drop` finishes, and
            // `self.raw` is a non-null `NativeSlot` created for `self.device`.
            unsafe { ffi::video_slot_free(self.device.raw.as_ptr(), self.raw) }
        }
    }
}
/// Lease on one rendered native GPU texture slot.
///
/// Keep this value alive until every GPU read of the underlying texture has
/// retired. Dropping it returns compatible slots to the decoder's pool.
pub struct GpuFrame {
    slot: Option<Slot>,
    pool: Weak<SlotPool<Slot>>,
    spec: SlotSpec,
    image: u64,
    sem: u64,
    value: u64,
}
impl GpuFrame {
    /// Prevent this slot from returning to the decoder pool on drop.
    ///
    /// Used by hosts that hold a COM reference without a GPU retirement callback
    /// so the decoder never overwrites the texture while the host reads it.
    #[cfg(windows)]
    pub fn disable_reuse(&mut self) {
        self.pool = Weak::new();
    }
    /// Whether the texture uses HDR10 PQ `RGBA16F` format (`false` means sRGB `RGBA8`).
    pub fn hdr(&self) -> bool {
        self.spec.format.is_hdr()
    }
    /// Rendered texture dimensions `(width, height)` in physical pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.spec.width, self.spec.height)
    }
    /// Raw native texture handle (`VkImage`, `ID3D12Resource*`, or `id<MTLTexture>`).
    pub fn image(&self) -> u64 {
        self.image
    }
    /// Vulkan timeline semaphore handle and wait value that signal render completion.
    pub fn ready(&self) -> (u64, u64) {
        (self.sem, self.value)
    }
    /// Native device that owns this GPU texture.
    pub fn device(&self) -> &Arc<Device> {
        &self
            .slot
            .as_ref()
            .expect("GpuFrame slot always present before Drop")
            .device
    }
}
impl Drop for GpuFrame {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take()
            && let Some(pool) = self.pool.upgrade()
        {
            pool.release(self.spec, slot);
        }
    }
}
/// Pixel storage for a rendered [`Frame`].
pub enum Pixels {
    /// Native GPU texture lease on the configured [`Device`].
    Gpu(GpuFrame),
    /// Packed 8-bit SDR RGBA bytes (`width * height * 4`).
    Rgba(Vec<u8>),
}

/// Rendered video frame. PTS and duration use microseconds relative to stream start.
pub struct Frame {
    /// Hardware or software decoder that produced this frame.
    pub decoder: DecoderKind,
    /// Original bit depth and FFmpeg color metadata before conversion.
    pub source_color: SourceColor,
    /// Presentation timestamp in microseconds.
    pub pts: i64,
    /// Frame duration in microseconds, when known.
    pub duration: i64,
    /// Rendered width in pixels.
    pub width: u32,
    /// Rendered height in pixels.
    pub height: u32,
    /// Whether decoding ran on hardware.
    pub hardware: bool,
    /// GPU texture lease or packed CPU RGBA bytes.
    pub pixels: Pixels,
    /// GPU color-conversion pass time in nanoseconds.
    pub pass_ns: u64,
    /// Subtitle mask bytes uploaded for this frame.
    pub mask_bytes: u64,
    /// Pixel bytes uploaded to the GPU for this frame.
    pub upload_bytes: u64,
    /// Pixel bytes downloaded from hardware memory for this frame.
    pub download_bytes: u64,
}

/// Media kind fixed when a `Codec` is opened, selecting the native output mode.
enum Media {
    Video,
    Audio { rate: u32, channels: u16 },
}

/// GPU rendering state retained only by video codecs opened with a [`Device`].
struct GpuState {
    // Dropped before `Codec`'s own device ref. Each `Slot` also holds an
    // `Arc<Device>`, so `Device` always outlives `video_slot_free`.
    pool: Arc<SlotPool<Slot>>,
    device: Arc<Device>,
}

/// Private shared owner of one native decoder (`AVCodecContext` plus optional
/// libass/libplacebo state). Only the typed wrappers in this module construct
/// it, and each calls just the operations valid for its media kind.
struct Codec {
    raw: NonNull<NativeDecoder>,
    // Retained until after `video_decoder_free` runs in `Drop`.
    gpu: Option<GpuState>,
    out: Output,
    valid: bool,
    input: Origin,
}
// SAFETY: A `Codec` and its FFmpeg/libass/libplacebo renderer are exclusively owned
// by one thread (`!Sync`), and `self.gpu` (`Arc<Device>`, `Arc<SlotPool<Slot>>`)
// is `Send + Sync`. `self.out.pixels` only borrows decoder-owned memory and is
// never dereferenced without `&mut self`.
unsafe impl Send for Codec {}
impl Drop for Codec {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `video_decoder` and is uniquely owned here.
        // `Drop::drop` runs before fields drop, so `self.gpu` keeps `Device` alive
        // throughout `video_decoder_free`.
        unsafe { ffi::video_decoder_free(self.raw.as_ptr()) }
    }
}
impl Codec {
    fn open(
        source: &Source,
        id: i32,
        media: Media,
        subtitle: i32,
        sidecar: Option<&Source>,
        device: Option<Arc<Device>>,
        thumbnail_threads: u16,
    ) -> Result<Self> {
        let (kind, rate, channels) = match media {
            Media::Video => (Kind::Video, 0, 0),
            Media::Audio { rate, channels } => {
                ensure!(rate > 0 && channels > 0, "invalid output format");
                let rate = c_int::try_from(rate).context("audio sample rate out of range")?;
                (Kind::Audio, rate, c_int::from(channels))
            }
        };
        let codec_name = metadata::track_codec(source, id, kind)
            .with_context(|| format!("invalid {kind:?} track {id}"))?;
        ensure!(
            subtitle < 0
                || metadata::has_track(sidecar.unwrap_or(source), subtitle, Kind::Subtitle),
            "invalid subtitle track"
        );
        #[cfg(not(any(windows, target_os = "macos")))]
        let decode_backend = device
            .as_deref()
            .map_or(0, |d| d.select_decode_backend(&codec_name));
        #[cfg(any(windows, target_os = "macos"))]
        let decode_backend = {
            let _ = &codec_name;
            0
        };
        // SAFETY: `source` (and `sidecar`, if present) are live opened `NativeSource`s
        // (`!Sync`, no concurrent mutation). If `device` is `Some`, its `Arc<Device>`
        // is stored inside the returned `Codec` and outlives `video_decoder_free`.
        // Stream indices and audio parameters are validated above; `rate == 0` selects
        // video output and is only passed for `Media::Video`.
        let raw = NonNull::new(unsafe {
            ffi::video_decoder(
                source.raw.as_ptr(),
                id,
                subtitle,
                device.as_ref().map_or(ptr::null_mut(), |d| d.raw.as_ptr()),
                rate,
                channels,
                sidecar.map_or(ptr::null_mut(), |s| s.raw.as_ptr()),
                c_int::from(thumbnail_threads),
                decode_backend,
            )
        })
        .with_context(|| format!("cannot initialize decoder for stream {id}"))?;
        Ok(Self {
            raw,
            gpu: device.map(|device| GpuState {
                pool: Arc::default(),
                device,
            }),
            out: Output::default(),
            valid: false,
            input: Origin {
                source: source.id,
                stream: id,
            },
        })
    }

    fn flush(&mut self, flush_subs: bool) {
        self.valid = false;
        self.out = Output::default();
        // SAFETY: `self.raw` is a live `NativeDecoder` borrowed exclusively.
        unsafe { ffi::video_decoder_flush(self.raw.as_ptr(), c_int::from(flush_subs)) }
    }

    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let ptr = match packet {
            Some(p) => {
                ensure!(p.origin() == self.input, "wrong decoder");
                p.as_ptr()
            }
            // NULL signals EOF drain to FFmpeg.
            None => ptr::null(),
        };
        // SAFETY: `self.raw` is borrowed exclusively and `ptr` is NULL or points to a
        // valid `AVPacket` read-only for the duration of `video_send`.
        check(unsafe { ffi::video_send(self.raw.as_ptr(), ptr) })?;
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<i64>> {
        self.valid = false;
        self.out = Output::default();
        // SAFETY: `self.raw` is borrowed exclusively and `self.out` is a valid writable
        // `Output` struct.
        self.valid = check(unsafe { ffi::video_receive(self.raw.as_ptr(), &mut self.out) })? != 0;
        Ok(self.valid.then_some(self.out.pts))
    }

    /// Convert the received frame of an audio codec to interleaved `f32` samples.
    fn samples(&mut self) -> Result<(i64, Vec<f32>)> {
        ensure!(self.valid, "no audio frame");
        self.valid = false;
        // SAFETY: Only `AudioDecoder` calls this, so `self.raw` was opened with an audio
        // output format, is borrowed exclusively and holds a freshly received audio
        // `AVFrame` (`self.valid`); `self.out` is writable.
        check(unsafe { ffi::video_audio(self.raw.as_ptr(), &mut self.out) })?;
        let samples = usize::try_from(self.out.samples).context("invalid audio sample count")?;
        if samples == 0 {
            return Ok((self.out.pts, Vec::new()));
        }
        let ptr = self.out.pixels.cast::<f32>();
        ensure!(!ptr.is_null(), "null audio sample buffer");
        ensure!(ptr.is_aligned(), "misaligned audio sample buffer");
        ensure!(
            samples <= isize::MAX as usize / std::mem::size_of::<f32>(),
            "audio buffer size overflow"
        );
        // SAFETY: `video_audio` succeeded and wrote `samples` initialized `f32`
        // (`AV_SAMPLE_FMT_FLT`) elements into `d->buf`, which is allocated via
        // `av_fast_malloc` (aligned >= 32 bytes), non-null, aligned for `f32`, within
        // `isize::MAX` bytes, and unmutated while `&mut self` is held.
        let data = unsafe { std::slice::from_raw_parts(ptr, samples) };
        Ok((self.out.pts, data.to_vec()))
    }

    /// Render the received frame of a video codec.
    fn render_at(&mut self, hdr: bool, delay: i64, size: Option<(u32, u32)>) -> Result<Frame> {
        ensure!(self.valid, "no video frame");
        let (width, height) = match size {
            Some((w, h)) => {
                validate_size(w, h)?;
                (w, h)
            }
            None => validate_output_extent(self.out.width, self.out.height)?,
        };
        self.valid = false;
        let o = &mut self.out;
        o.width = width as c_int;
        o.height = height as c_int;
        let spec = SlotSpec::new(width, height, hdr);
        let decoder = DecoderKind::from_native(o.decoder);
        let source_color = SourceColor {
            depth: o.depth,
            primaries: o.primaries,
            transfer: o.transfer,
            matrix: o.matrix,
            range: o.range,
        };
        let mut out = Frame {
            decoder,
            source_color,
            pts: o.pts,
            duration: o.duration,
            width,
            height,
            hardware: o.hardware != 0,
            pixels: Pixels::Rgba(Vec::new()),
            pass_ns: 0,
            mask_bytes: 0,
            upload_bytes: 0,
            download_bytes: 0,
        };
        if let Some(gpu) = &self.gpu {
            let mut slot = gpu
                .pool
                .acquire(spec)
                .unwrap_or_else(|| Slot::empty(gpu.device.clone()));
            o.image = 0;
            o.sem = 0;
            o.value = 0;
            o.pass_ns = 0;
            o.mask_bytes = 0;
            o.upload_bytes = 0;
            // SAFETY: Only `VideoDecoder` and `ThumbnailVideo` call this, so `self.raw` is
            // an exclusively borrowed video decoder holding a valid decoded frame
            // (`self.valid`), `o` has validated dimensions in `1..=16384`, and
            // `slot.raw` is either NULL or a retired slot belonging to `gpu.device`
            // with matching `spec` (whose `Arc<Device>` stays alive inside `slot`).
            let rendered = unsafe {
                ffi::video_render_gpu(
                    self.raw.as_ptr(),
                    o,
                    &mut slot.raw,
                    c_int::from(spec.format.is_hdr()),
                    delay,
                )
            };
            #[cfg(not(any(windows, target_os = "macos")))]
            let ready =
                rendered >= 0 && !slot.raw.is_null() && o.image != 0 && o.sem != 0 && o.value != 0;
            #[cfg(any(windows, target_os = "macos"))]
            let ready = rendered >= 0 && !slot.raw.is_null() && o.image != 0;
            if ready {
                out.pixels = Pixels::Gpu(GpuFrame {
                    slot: Some(slot),
                    pool: Arc::downgrade(&gpu.pool),
                    spec,
                    image: o.image,
                    sem: o.sem,
                    value: o.value,
                });
                out.pass_ns = o.pass_ns;
                out.mask_bytes = o.mask_bytes;
                out.upload_bytes = o.upload_bytes;
                return Ok(out);
            }
            // On failure `slot` drops here (freeing any native allocation)
            // without returning to the pool, then falls back to CPU RGBA.
        }
        o.download_bytes = 0;
        // SAFETY: `o` is a valid `Output` with dimensions validated in `1..=16384`.
        let len = usize::try_from(check(unsafe { ffi::video_rgba_size(o) })?)
            .context("invalid RGBA buffer size")?;
        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .context("RGBA buffer size overflow")?;
        ensure!(len == expected_len, "unexpected RGBA buffer size");
        // Leave 64 bytes of trailing padding for swscale SIMD stores at the end of the last row.
        let capacity = len.checked_add(64).context("RGBA padding overflow")?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(capacity)?;
        // SAFETY: `rgba` has at least `len + 64` writable bytes (`len == width * height * 4`),
        // `self.raw` holds a valid decoded video frame borrowed exclusively, and
        // `video_render_rgba` retains no pointer to `rgba`.
        check(unsafe { ffi::video_render_rgba(self.raw.as_ptr(), o, rgba.as_mut_ptr(), delay) })?;
        // SAFETY: `video_render_rgba` only returns `>= 0` after `sws_scale` writes all
        // `height` rows of `4 * width` packed RGBA bytes (and any rotation writes every
        // pixel bijectively), initializing all `len` bytes. Trailing padding is never exposed.
        unsafe { rgba.set_len(len) };
        out.download_bytes = o.download_bytes;
        out.upload_bytes = len as u64;
        out.pixels = Pixels::Rgba(rgba);
        Ok(out)
    }
}

/// Where a video decoder's subtitle cues come from.
#[derive(Clone, Copy)]
enum Subtitles {
    None,
    /// Packets of this stream from the decoder's own source.
    Embedded(Origin),
    /// Every cue was loaded from a local file when the decoder opened.
    Sidecar,
}

/// Exclusive single-thread video decoder. It owns the subtitle renderer, so
/// embedded subtitle packets go to [`send_subtitle`](Self::send_subtitle).
///
/// `VideoDecoder` is `Send` and `!Sync`.
///
/// ```compile_fail,E0277
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<wgpu_video_native::VideoDecoder>();
/// ```
pub struct VideoDecoder {
    codec: Codec,
    subtitles: Subtitles,
}
impl VideoDecoder {
    /// Discard decoded pictures. Embedded subtitle cues are also discarded,
    /// while cues loaded from a sidecar file stay available because they cannot
    /// be re-read from the stream.
    pub fn flush(&mut self) {
        let flush_subs = !matches!(self.subtitles, Subtitles::Sidecar);
        self.codec.flush(flush_subs);
    }
    /// Send a video packet from this decoder's track, or `None` to drain at EOF.
    pub fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        self.codec.send(packet)
    }
    /// Whether `packet` is from this decoder's embedded subtitle track.
    pub fn is_subtitle(&self, packet: &Packet) -> bool {
        matches!(self.subtitles, Subtitles::Embedded(origin) if packet.origin() == origin)
    }
    /// Queue an embedded subtitle cue for compositing onto later pictures.
    pub fn send_subtitle(&mut self, packet: &Packet) -> Result<()> {
        ensure!(
            self.is_subtitle(packet),
            "not this decoder's subtitle track"
        );
        // SAFETY: `self.codec.raw` is borrowed exclusively and `packet.as_ptr()` points
        // to a valid `AVPacket` read-only for the duration of `video_sub`.
        unsafe { ffi::video_sub(self.codec.raw.as_ptr(), packet.as_ptr()) };
        Ok(())
    }
    /// Receive the next picture's presentation time in microseconds. Render it
    /// before calling `receive` again.
    pub fn receive(&mut self) -> Result<Option<i64>> {
        self.codec.receive()
    }
    /// Duration of the last received picture in microseconds.
    pub fn frame_duration(&self) -> i64 {
        self.codec.out.duration
    }
    /// Render the last received picture at coded resolution and coded orientation.
    /// The host applies [`Track::rotation`](crate::Track::rotation) during display.
    pub fn render(&mut self, hdr: bool, delay: i64) -> Result<Frame> {
        self.codec.render_at(hdr, delay, None)
    }
    /// Render the last received picture at `size` (or coded resolution on `None`)
    /// in coded orientation, rasterizing ASS subtitles at that size.
    pub fn render_at(&mut self, hdr: bool, delay: i64, size: Option<(u32, u32)>) -> Result<Frame> {
        self.codec.render_at(hdr, delay, size)
    }
}

/// Exclusive single-thread audio decoder producing interleaved `f32` samples
/// at the rate and channel count it was opened with.
///
/// `AudioDecoder` is `Send` and `!Sync`.
///
/// ```compile_fail,E0277
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<wgpu_video_native::AudioDecoder>();
/// ```
pub struct AudioDecoder {
    codec: Codec,
}
impl AudioDecoder {
    /// Discard decoded and resampler-buffered audio.
    pub fn flush(&mut self) {
        self.codec.flush(false);
    }
    /// Send an audio packet from this decoder's track, or `None` to drain at EOF.
    pub fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        self.codec.send(packet)
    }
    /// Receive the next block as its presentation time and interleaved samples.
    pub fn receive(&mut self) -> Result<Option<(i64, Vec<f32>)>> {
        if self.codec.receive()?.is_none() {
            return Ok(None);
        }
        self.codec.samples().map(Some)
    }
}

/// Single-owner thumbnail decoder with one retained picture and one lookahead picture.
///
/// `ThumbnailVideo` is `Send` and `!Sync`.
///
/// ```compile_fail,E0277
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<wgpu_video_native::ThumbnailVideo>();
/// ```
pub struct ThumbnailVideo {
    decoder: Codec,
    held: Option<Output>,
}
// SAFETY: `ThumbnailVideo` exclusively owns its `Codec` (`Send`, `!Sync`) and
// video-only `Output` metadata (`held.pixels` is never populated for video).
unsafe impl Send for ThumbnailVideo {}
impl ThumbnailVideo {
    /// Discard both the held picture and decoder state.
    pub fn flush(&mut self) {
        self.held = None;
        self.decoder.flush(false);
    }
    /// Send a video packet from this decoder's track, or `None` to drain at EOF.
    pub fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        self.decoder.send(packet)
    }
    /// Receive the next lookahead picture's presentation time in microseconds.
    pub fn receive(&mut self) -> Result<Option<i64>> {
        self.decoder.receive()
    }
    /// Promote the last received picture into the held slot without copying pixels.
    pub fn hold(&mut self) -> Result<()> {
        ensure!(self.decoder.valid, "no decoded picture");
        self.held = Some(self.decoder.out);
        self.decoder.valid = false;
        // SAFETY: Only `Source::thumbnail_video` (with `threads > 0`) constructs
        // `ThumbnailVideo`, so `media.c` allocated both `frame` and `held` `AVFrame`s.
        unsafe { ffi::video_swap_picture(self.decoder.raw.as_ptr()) };
        Ok(())
    }
    /// Render the held picture at `size`, baking stream rotation into the output
    /// pixels without consuming the lookahead picture.
    pub fn render(&mut self, size: (u32, u32)) -> Result<Frame> {
        /// Restores the swapped `AVFrame` headers and lookahead metadata even on unwind.
        struct SwapGuard<'a> {
            decoder: &'a mut Codec,
            next: Output,
            valid: bool,
        }
        impl Drop for SwapGuard<'_> {
            fn drop(&mut self) {
                // SAFETY: Reverses the `video_swap_picture` performed when creating
                // `SwapGuard` on this thumbnail decoder.
                unsafe { ffi::video_swap_picture(self.decoder.raw.as_ptr()) };
                self.decoder.out = self.next;
                self.decoder.valid = self.valid;
            }
        }

        validate_size(size.0, size.1)?;
        let held = self.held.context("no held picture")?;
        let d = &mut self.decoder;
        let next = std::mem::replace(&mut d.out, held);
        let valid = std::mem::replace(&mut d.valid, true);
        // SAFETY: Only `Source::thumbnail_video` constructs `ThumbnailVideo` with both
        // `frame` and `held` allocated; `SwapGuard` unconditionally swaps them back.
        unsafe { ffi::video_swap_picture(d.raw.as_ptr()) };
        let guard = SwapGuard {
            decoder: d,
            next,
            valid,
        };
        guard.decoder.render_at(false, 0, Some(size))
    }
}

impl Source {
    /// Video decoder for track `id`. A `subtitle` track index of this source
    /// (or `-1` for none) is composited onto rendered pictures.
    pub fn video(
        &self,
        id: i32,
        subtitle: i32,
        device: Option<Arc<Device>>,
    ) -> Result<VideoDecoder> {
        let subtitle = if subtitle >= 0 { subtitle } else { -1 };
        let codec = Codec::open(self, id, Media::Video, subtitle, None, device, 0)?;
        let subtitles = if subtitle >= 0 {
            Subtitles::Embedded(Origin {
                source: self.id,
                stream: subtitle,
            })
        } else {
            Subtitles::None
        };
        Ok(VideoDecoder { codec, subtitles })
    }
    /// Video decoder compositing every cue of the first subtitle track in the
    /// local file `path`, loaded up front.
    pub fn with_subtitles(
        &self,
        id: i32,
        path: &str,
        device: Option<Arc<Device>>,
    ) -> Result<VideoDecoder> {
        let metadata = std::fs::metadata(path)?;
        ensure!(
            metadata.is_file() && metadata.len() <= 32 * 1024 * 1024,
            "expected a local subtitle file up to 32 MiB"
        );
        let mut subs = Self::open(path)?;
        let track = subs
            .info()
            .first(Kind::Subtitle)
            .context("no subtitle stream")?;
        subs.select(-1, -1, track);
        let codec = Codec::open(self, id, Media::Video, track, Some(&subs), device, 0)?;
        let mut raw = AvPacket::alloc()?;
        while let Some(meta) = subs.read_into(&mut raw)? {
            if meta.stream == track {
                // SAFETY: `codec.raw` is an exclusively owned `NativeDecoder` and `raw` is a
                // valid populated `AVPacket` borrowed immutably by `video_sub`.
                unsafe { ffi::video_sub(codec.raw.as_ptr(), raw.as_ptr()) };
            }
            raw.unref();
        }
        Ok(VideoDecoder {
            codec,
            subtitles: Subtitles::Sidecar,
        })
    }
    /// Video-only decoder with a spare picture for presentation-time lookahead.
    pub fn thumbnail_video(
        &self,
        id: i32,
        device: Option<Arc<Device>>,
        threads: u16,
    ) -> Result<ThumbnailVideo> {
        ensure!(threads > 0, "thumbnail decoder needs at least one thread");
        Ok(ThumbnailVideo {
            decoder: Codec::open(self, id, Media::Video, -1, None, device, threads)?,
            held: None,
        })
    }
    /// Audio decoder for track `id`, resampling to `rate` Hz and `channels`.
    pub fn audio(&self, id: i32, rate: u32, channels: u16) -> Result<AudioDecoder> {
        let codec = Codec::open(self, id, Media::Audio { rate, channels }, -1, None, None, 0)?;
        Ok(AudioDecoder { codec })
    }
    /// Seek with a freshly initialized video decoder of this source. Restore
    /// active embedded cues when the local demuxer supports subtitle preroll.
    pub fn seek_video(&mut self, decoder: &mut VideoDecoder, us: i64) -> Result<()> {
        ensure!(
            decoder.codec.input.source == self.id,
            "video decoder belongs to another source"
        );
        if let Subtitles::Embedded(subtitle) = decoder.subtitles {
            // SAFETY: Both `self.raw` (opened `NativeSource`) and `decoder.codec.raw` (live
            // `NativeDecoder` opened from `self`) are borrowed exclusively for the duration
            // of `video_preroll`, which bounds-checks the subtitle stream index.
            unsafe {
                ffi::video_preroll(
                    self.raw.as_ptr(),
                    decoder.codec.raw.as_ptr(),
                    subtitle.stream,
                    us,
                )
            }
        }
        self.seek(us)
    }
}
