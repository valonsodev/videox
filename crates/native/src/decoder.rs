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
//! use videox_native::Decoder;
//! ```
//!
//! ```compile_fail,E0603
//! let _ = std::mem::size_of::<videox_native::decoder::Codec>();
//! ```
//!
//! Audio decoders cannot render, seek with a video decoder, or accept subtitles.
//!
//! ```compile_fail,E0599
//! fn render(audio: &mut videox_native::AudioDecoder) {
//!     let _ = audio.render(false, 0);
//! }
//! ```
//!
//! ```compile_fail,E0308
//! fn seek(source: &mut videox_native::Source, audio: &mut videox_native::AudioDecoder) {
//!     let _ = source.seek_video(audio, 0);
//! }
//! ```
//!
//! ```compile_fail,E0599
//! fn subtitle(audio: &mut videox_native::AudioDecoder, packet: &videox_native::Packet) {
//!     let _ = audio.send_subtitle(packet);
//! }
//! ```
//!
//! Video and thumbnail decoders never yield audio samples.
//!
//! ```compile_fail,E0308
//! fn samples(video: &mut videox_native::VideoDecoder) {
//!     let _: Option<(i64, Vec<f32>)> = video.receive().unwrap();
//! }
//! ```
//!
//! ```compile_fail,E0599
//! fn samples(video: &mut videox_native::VideoDecoder) {
//!     let _ = video.audio();
//! }
//! ```
//!
//! ```compile_fail,E0308
//! fn seek(source: &mut videox_native::Source, thumb: &mut videox_native::ThumbnailVideo) {
//!     let _ = source.seek_video(thumb, 0);
//! }
//! ```
//!
//! Constructors return the typed decoder for their media kind.
//!
//! ```compile_fail,E0308
//! fn open(source: &videox_native::Source) {
//!     let _: videox_native::VideoDecoder = source.audio(1, 48_000, 2).unwrap();
//! }
//! ```
//!
//! ```compile_fail,E0308
//! fn open(source: &videox_native::Source) {
//!     let _: videox_native::AudioDecoder = source.video(0, -1, None).unwrap();
//! }
//! ```

use crate::ffi::{self, NativeDecoder, Output};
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
    #[cfg(not(any(windows, target_os = "macos")))]
    raw: *mut ffi::NativeSlot,
    #[cfg(any(windows, target_os = "macos"))]
    texture: Option<crate::backend::Texture>,
    device: Arc<Device>,
}
impl Slot {
    fn empty(device: Arc<Device>) -> Self {
        Self {
            #[cfg(not(any(windows, target_os = "macos")))]
            raw: ptr::null_mut(),
            #[cfg(any(windows, target_os = "macos"))]
            texture: None,
            device,
        }
    }
}
// SAFETY: A `Slot` is uniquely owned by one `GpuFrame` or stored in the `SlotPool`.
// Vulkan waits for retirement before freeing the slot. COM and Metal textures
// support cross-thread release. The device is dropped after its textures.
unsafe impl Send for Slot {}
// SAFETY: Rendering and destruction only access texture storage exclusively.
unsafe impl Sync for Slot {}
#[cfg(not(any(windows, target_os = "macos")))]
impl Drop for Slot {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: We own the retired slot and retain its device through destruction.
            unsafe { self.device.vk.wait_slot(self.raw) }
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
    /// Normalized bounding box of rendered text subtitles in coded frame
    /// orientation, or `None` when this frame shows no text subtitles.
    pub subtitle_bounds: Option<crate::SubtitleBounds>,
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
    origin: i64,
    next: i64,
    subtitle_origin: i64,
}
// SAFETY: A `Codec` and its FFmpeg/libass/libplacebo renderer are exclusively owned
// by one thread (`!Sync`), and `self.gpu` (`Arc<Device>`, `Arc<SlotPool<Slot>>`)
// is `Send + Sync`. Output contains only scalar metadata.
unsafe impl Send for Codec {}
impl Drop for Codec {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `video_decoder` and is uniquely owned here.
        // `Drop::drop` runs before fields drop, so `self.gpu` keeps `Device` alive
        // throughout `video_decoder_free`.
        unsafe { ffi::video_decoder_free(self.raw.as_ptr()) }
    }
}
// Both FFmpeg frame and subtitle timestamps may be missing. Subtitle packets
// provide a second timestamp before we fall back to the next expected frame.
extern "C" fn timestamp(pts: i64, packet: i64, origin: i64, next: i64) -> i64 {
    let value = if pts == ffi::AV_NOPTS_VALUE {
        packet
    } else {
        pts
    };
    if value == ffi::AV_NOPTS_VALUE {
        next
    } else {
        value.saturating_sub(origin)
    }
}

fn open_with_fallback<T>(
    mut config: ffi::DecodeConfig,
    thumbnail_threads: u16,
    mut open: impl FnMut(&ffi::DecodeConfig, &mut i32) -> Option<T>,
) -> Option<T> {
    let mut failed = 0;
    if config.backend != 0 {
        let result = open(&config, &mut failed);
        if failed == 0 || result.is_some() {
            return result;
        }
        config.backend = 0;
    }
    // Slice threading avoids waiting for future frames on single-picture previews.
    if thumbnail_threads != 0 {
        config.threads = thumbnail_threads.into();
    }
    open(&config, &mut failed)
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
        let (codec_name, rotation) = metadata::track_codec(source, id, kind)
            .with_context(|| format!("invalid {kind:?} track {id}"))?;
        ensure!(
            subtitle < 0
                || metadata::has_track(sidecar.unwrap_or(source), subtitle, Kind::Subtitle),
            "invalid subtitle track"
        );
        #[cfg(not(any(windows, target_os = "macos")))]
        let (backend, cuda) = {
            let mut backend = device
                .as_deref()
                .map_or(0, |d| d.select_decode_backend(&codec_name));
            let mut cuda = None;
            if backend == crate::vulkan::VulkanDecodeBackend::Nvdec.as_native() {
                cuda = device
                    .as_ref()
                    .and_then(|d| crate::vulkan::cuda::Adapter::find(d.vk.uuid));
                if cuda.is_none() {
                    backend = 0;
                }
            }
            (backend, cuda)
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let ordinal = cuda.as_ref().map_or(-1, |a| a.ordinal);
        #[cfg(any(windows, target_os = "macos"))]
        let (backend, ordinal) = {
            let _ = codec_name;
            (i32::from(device.is_some()), -1)
        };
        let config = ffi::DecodeConfig {
            backend,
            ordinal,
            rotation,
            threads: if kind == Kind::Video { 4 } else { 1 },
            thumbnail: i32::from(thumbnail_threads != 0),
        };
        let raw = open_with_fallback(config, thumbnail_threads, |config, failed| {
            // SAFETY: Streams and format are validated. Sources and the config are
            // live throughout this call, and Codec retains the device on success.
            NonNull::new(unsafe {
                ffi::video_decoder(
                    source.raw.as_ptr(),
                    id,
                    subtitle,
                    device.as_ref().map_or(ptr::null_mut(), |d| d.raw.as_ptr()),
                    rate,
                    channels,
                    sidecar.map_or(ptr::null_mut(), |s| s.raw.as_ptr()),
                    config,
                    failed,
                )
            })
        })
        .with_context(|| format!("cannot initialize decoder for stream {id}"))?;
        Ok(Self {
            raw,
            origin: source.origin,
            next: 0,
            subtitle_origin: if sidecar.is_some() { 0 } else { source.origin },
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

    fn subtitle_ops(&self) -> ffi::SubtitleOps {
        ffi::SubtitleOps {
            origin: self.subtitle_origin,
            next: self.next,
            timestamp,
            palette: crate::pixels::palette_row,
        }
    }

    fn flush(&mut self, flush_subs: bool) {
        self.next = 0;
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
        if self.valid {
            self.out.pts = timestamp(self.out.pts, ffi::AV_NOPTS_VALUE, self.origin, self.next);
            self.next = self.out.pts.saturating_add(self.out.duration);
        }
        Ok(self.valid.then_some(self.out.pts))
    }

    /// Convert the received frame of an audio codec to interleaved `f32` samples.
    fn samples(&mut self) -> Result<(i64, Vec<f32>)> {
        ensure!(self.valid, "no audio frame");
        self.valid = false;
        let mut delay = 0;
        // SAFETY: The codec holds a fresh audio frame. Preparing the resampler
        // returns an upper bound in interleaved samples for this exact input.
        let capacity = check(unsafe { ffi::video_audio_size(self.raw.as_ptr(), &mut delay) })?;
        let mut data = Vec::new();
        data.try_reserve_exact(capacity.max(1) as usize)?;
        // SAFETY: Exclusive access keeps the prepared frame and converter stable.
        // swr_convert writes at most capacity floats and retains no pointer.
        let count =
            check(unsafe { ffi::video_audio(self.raw.as_ptr(), data.as_mut_ptr(), capacity) })?;
        ensure!(count <= capacity, "invalid audio sample count");
        // SAFETY: On success the converter initialized exactly count samples.
        unsafe { data.set_len(count as usize) };
        Ok((self.out.pts.saturating_sub(delay), data))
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
        let now = o.pts.saturating_sub(delay);
        let coded = (o.width, o.height);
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
            subtitle_bounds: None,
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
            #[cfg(not(any(windows, target_os = "macos")))]
            // SAFETY: Exclusive decoded frame, validated output extent, and a
            // fresh or retired Vulkan slot with matching format and dimensions.
            let ready = unsafe {
                ffi::video_render_gpu(
                    self.raw.as_ptr(),
                    o,
                    &mut slot.raw,
                    c_int::from(spec.format.is_hdr()),
                    now,
                ) >= 0
                    && !slot.raw.is_null()
                    && o.image != 0
                    && o.sem != 0
                    && o.value != 0
            };
            #[cfg(any(windows, target_os = "macos"))]
            // SAFETY: The codec and slot belong to this device. The pool only
            // returns retired textures matching the requested output spec.
            let ready = unsafe {
                gpu.device
                    .backend
                    .render(gpu.device.raw, self.raw, o, &mut slot.texture, spec, now)
            }
            .is_ok();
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
                out.subtitle_bounds = self.subtitle_bounds();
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
        let turns =
            check(unsafe { ffi::video_render_rgba(self.raw.as_ptr(), o, rgba.as_mut_ptr()) })?;
        // SAFETY: A successful sws_scale initializes every packed pixel, including
        // when source and destination dimensions are transposed. Padding stays hidden.
        unsafe { rgba.set_len(len) };
        if turns != 0 {
            rgba = crate::pixels::rotate(rgba, width as usize, height as usize, turns)?;
        } else {
            // SAFETY: The decoder remains exclusively borrowed while all layers are read.
            let layers = unsafe { crate::pixels::Layers::new(self.raw, o, now) };
            for layer in layers {
                layer.blend(&mut rgba, (width as usize, height as usize), coded);
            }
        }
        out.download_bytes = o.download_bytes;
        out.upload_bytes = len as u64;
        out.pixels = Pixels::Rgba(rgba);
        out.subtitle_bounds = if turns == 0 {
            self.subtitle_bounds()
        } else {
            None
        };
        Ok(out)
    }

    fn subtitle_bounds(&mut self) -> Option<crate::SubtitleBounds> {
        let mut out = [0f64; 4];
        // SAFETY: `self.raw` is borrowed exclusively and `out` has the four
        // doubles `video_sub_bounds` writes.
        let found = unsafe { ffi::video_sub_bounds(self.raw.as_ptr(), out.as_mut_ptr()) };
        (found != 0).then(|| crate::SubtitleBounds {
            x: out[0] as f32,
            y: out[1] as f32,
            width: out[2] as f32,
            height: out[3] as f32,
        })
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
/// assert_sync::<videox_native::VideoDecoder>();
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
        unsafe {
            ffi::video_sub(
                self.codec.raw.as_ptr(),
                packet.as_ptr(),
                &self.codec.subtitle_ops(),
            )
        };
        Ok(())
    }
    /// Restyle this decoder's plain text subtitles for later pictures, or
    /// restore the track's own style with `None`. Returns whether the track
    /// accepted the override: ASS, SSA and picture subtitles keep their own
    /// look, and so does a decoder without subtitles.
    pub fn set_subtitle_style(&mut self, style: Option<&crate::SubtitleStyle>) -> bool {
        let font = style
            .and_then(|s| s.font.as_deref())
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .and_then(|f| std::ffi::CString::new(f).ok());
        let raw = match style {
            Some(s) => {
                let scale = if s.scale.is_finite() {
                    s.scale.clamp(0.25, 4.0)
                } else {
                    1.0
                };
                let edge_width = if s.edge_width.is_finite() {
                    s.edge_width.clamp(0.0, 0.05)
                } else {
                    0.005
                };
                let (v_anchor, v_margin) = match s.position {
                    None => (0, 0.0),
                    Some(crate::SubtitlePosition::Bottom(m)) => (
                        1,
                        if m.is_finite() {
                            f64::from(m.clamp(0.0, 1.0))
                        } else {
                            0.0
                        },
                    ),
                    Some(crate::SubtitlePosition::Top(m)) => (
                        2,
                        if m.is_finite() {
                            f64::from(m.clamp(0.0, 1.0))
                        } else {
                            0.0
                        },
                    ),
                };
                let (align, center) = match s.align {
                    crate::SubtitleAlign::Left => (0, 0.5),
                    crate::SubtitleAlign::Center => (1, 0.5),
                    crate::SubtitleAlign::Right => (2, 0.5),
                    crate::SubtitleAlign::CenterAt(c) => (
                        3,
                        if c.is_finite() {
                            f64::from(c.clamp(0.1, 0.9))
                        } else {
                            0.5
                        },
                    ),
                };
                ffi::SubStyle {
                    scale: f64::from(scale),
                    text: s.text.to_rgba_u32(),
                    outline: s.edge_color.to_rgba_u32(),
                    back: s.background.to_rgba_u32(),
                    edge: match s.edge {
                        crate::SubtitleEdge::None => 0,
                        crate::SubtitleEdge::Outline => 1,
                        crate::SubtitleEdge::Shadow => 2,
                    },
                    v_anchor,
                    v_margin,
                    font: font.as_ref().map_or(std::ptr::null(), |f| f.as_ptr()),
                    enabled: 1,
                    edge_width: f64::from(edge_width),
                    bold: c_int::from(s.bold),
                    align,
                    center,
                }
            }
            None => ffi::SubStyle {
                scale: 1.0,
                text: 0,
                outline: 0,
                back: 0,
                edge: 0,
                v_anchor: 0,
                v_margin: 0.0,
                font: std::ptr::null(),
                enabled: 0,
                edge_width: 0.0,
                bold: 0,
                align: 1,
                center: 0.5,
            },
        };
        // SAFETY: `self.codec.raw` is borrowed exclusively, and `raw` with the
        // font string it points to outlives the call, which copies what it keeps.
        unsafe { ffi::video_sub_style(self.codec.raw.as_ptr(), &raw) != 0 }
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
/// assert_sync::<videox_native::AudioDecoder>();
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
/// assert_sync::<videox_native::ThumbnailVideo>();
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
                unsafe { ffi::video_sub(codec.raw.as_ptr(), raw.as_ptr(), &codec.subtitle_ops()) };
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
        if let Subtitles::Embedded(subtitle) = decoder.subtitles
            && us > 0
        {
            // SAFETY: Both `self.raw` (opened `NativeSource`) and `decoder.codec.raw` (live
            // `NativeDecoder` opened from `self`) are borrowed exclusively for the duration
            // of `video_preroll`, which bounds-checks the subtitle stream index.
            unsafe {
                ffi::video_preroll(
                    self.raw.as_ptr(),
                    decoder.codec.raw.as_ptr(),
                    subtitle.stream,
                    self.origin.saturating_add((us - 30_000_000).max(0)),
                    self.origin.saturating_add(us),
                    &decoder.codec.subtitle_ops(),
                )
            }
        }
        self.seek(us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn presentation_time() {
        let missing = ffi::AV_NOPTS_VALUE;
        assert_eq!(timestamp(missing, missing, 500000, 1200000), 1200000);
        assert_eq!(timestamp(missing, 1000000, 500000, 1200000), 500000);
        assert_eq!(timestamp(800000, 1000000, 500000, 1200000), 300000);
        assert_eq!(timestamp(i64::MAX, missing, -1, 0), i64::MAX);
    }
    #[test]
    fn retry_only_failed_hardware_open() {
        for failed in [0, 1] {
            let config = ffi::DecodeConfig {
                backend: 2,
                ordinal: 3,
                threads: 4,
                rotation: 0,
                thumbnail: 1,
            };
            let mut attempts = vec![];
            let result = open_with_fallback(config, 2, |cfg, flag| {
                attempts.push((cfg.backend, cfg.threads));
                *flag = failed;
                (cfg.backend == 0).then_some(())
            });
            assert_eq!(result.is_some(), failed == 1);
            assert_eq!(attempts, [(2, 4), (0, 2)][..1 + failed as usize]);
        }
    }
}
