//! Internal ownership boundary for FFmpeg, libass and libplacebo.

mod ffi;
mod metadata;
mod packet;

pub use metadata::{DecoderKind, Kind, MediaInfo, SourceColor, Track};
pub use packet::Packet;

use anyhow::{Context, Result, bail, ensure};
use ffi::{AVERROR_INVALIDDATA, NativeDecoder, NativeDevice, NativeSlot, NativeSource, Output};
use packet::AvPacket;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, NonNull},
    sync::{Arc, Mutex, Weak},
};

/// FFmpeg rejected a damaged packet. Fatal errors have a different type.
#[derive(Debug)]
pub struct InvalidData;
impl std::fmt::Display for InvalidData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid media data")
    }
}
impl std::error::Error for InvalidData {}

fn check(n: i32) -> Result<i32> {
    if n < 0 {
        if n == AVERROR_INVALIDDATA {
            return Err(InvalidData.into());
        }
        let mut buf = [0 as c_char; 128];
        unsafe {
            ffi::av_strerror(n, buf.as_mut_ptr(), buf.len());
            bail!("{}", CStr::from_ptr(buf.as_ptr()).to_string_lossy())
        }
    }
    Ok(n)
}

pub struct Device {
    raw: NonNull<NativeDevice>,
    handle: u64,
    family: u32,
    // Keep the host instance alive for native device destruction.
    _owner: Box<dyn Send + Sync>,
}
// Native references are immutable after init. libplacebo and FFmpeg coordinate queue access.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}
impl Device {
    /// # Safety
    /// The Vulkan handles and feature chain must be valid, all extension strings must be static and
    /// from the same adapter. Owner must keep the instance alive until dropped.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub unsafe fn new(
        instance: u64,
        physical: u64,
        extensions: &[*const c_char],
        features: *const c_void,
        owner: impl Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        let (mut handle, mut family) = (0, 0);
        let raw = NonNull::new(unsafe {
            ffi::video_device_new(
                instance,
                physical,
                extensions.as_ptr(),
                extensions.len() as _,
                features,
                &mut handle,
                &mut family,
            )
        })
        .context("no compatible Vulkan video device or safely synchronized graphics queue")?;
        Ok(Arc::new(Self {
            raw,
            handle,
            family,
            _owner: Box::new(owner),
        }))
    }
    /// # Safety
    /// Pointers must refer to the host Metal device or D3D12 device and its
    /// direct queue, kept live by owner.
    #[cfg(any(windows, target_os = "macos"))]
    pub unsafe fn platform(
        device: *mut c_void,
        queue: *mut c_void,
        owner: impl Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        let raw = NonNull::new(unsafe { ffi::video_platform_new(device, queue) })
            .context("native video initialization failed")?;
        Ok(Arc::new(Self {
            raw,
            handle: device as u64,
            family: 0,
            _owner: Box::new(owner),
        }))
    }
    /// # Safety
    /// The caller must have exclusive access to the host queue.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub unsafe fn wait_idle(&self) -> i32 {
        unsafe { ffi::video_device_wait_idle(self.raw.as_ptr()) }
    }
    pub fn handle(&self) -> u64 {
        self.handle
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn host_queue(&self) -> u32 {
        unsafe { ffi::video_host_queue(self.raw.as_ptr()) }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn internally_synchronized(&self) -> bool {
        unsafe { ffi::video_internal_sync(self.raw.as_ptr()) != 0 }
    }
    pub fn family(&self) -> u32 {
        self.family
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe { ffi::video_device_free(self.raw.as_ptr()) }
    }
}

struct Slot {
    raw: *mut NativeSlot,
    device: Arc<Device>,
}
// Each slot has a single owner or lives in the locked free list.
unsafe impl Send for Slot {}
unsafe impl Sync for Slot {}
impl Drop for Slot {
    fn drop(&mut self) {
        unsafe { ffi::video_slot_free(self.device.raw.as_ptr(), self.raw) }
    }
}
type Slots = Mutex<Vec<Slot>>;
pub struct GpuFrame {
    slot: Option<Slot>,
    pool: Weak<Slots>,
    image: u64,
    sem: u64,
    value: u64,
    hdr: bool,
    size: (u32, u32),
}
impl GpuFrame {
    /// For hosts which hold their own COM reference but cannot signal when
    /// the resource has retired. The decoder must never write to it again.
    #[cfg(windows)]
    pub fn disable_reuse(&mut self) {
        self.pool = Weak::new();
    }
    pub fn hdr(&self) -> bool {
        self.hdr
    }
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
    pub fn image(&self) -> u64 {
        self.image
    }
    pub fn ready(&self) -> (u64, u64) {
        (self.sem, self.value)
    }
    pub fn device(&self) -> &Arc<Device> {
        &self.slot.as_ref().unwrap().device
    }
}
impl Drop for GpuFrame {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.upgrade() {
            let mut slots = pool.lock().unwrap();
            if slots.len() < 8 {
                slots.push(self.slot.take().unwrap());
            }
        }
    }
}
pub enum Pixels {
    Gpu(GpuFrame),
    Rgba(Vec<u8>),
}

/// Decoded output. PTS and duration use microseconds relative to stream start.
pub struct Frame {
    pub decoder: DecoderKind,
    pub source_color: SourceColor,
    pub pts: i64,
    pub duration: i64,
    pub width: u32,
    pub height: u32,
    pub hardware: bool,
    pub pixels: Pixels,
    pub pass_ns: u64,
    pub mask_bytes: u64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
}

struct SourceHandle(NonNull<NativeSource>);
// Only the atomic interrupt flag can be accessed by another thread.
unsafe impl Send for SourceHandle {}
unsafe impl Sync for SourceHandle {}
impl Drop for SourceHandle {
    fn drop(&mut self) {
        unsafe { ffi::video_close(self.0.as_ptr()) }
    }
}

#[derive(Clone)]
pub struct Interrupt(Weak<SourceHandle>);
impl Interrupt {
    pub fn set(&self, flag: bool) {
        if let Some(s) = self.0.upgrade() {
            unsafe { ffi::video_abort(s.0.as_ptr(), flag as _) }
        }
    }
}

pub struct Source(Arc<SourceHandle>);
impl Source {
    pub fn open(url: &str) -> Result<Self> {
        Self::open_with_headers(url, None)
    }
    /// Opens `url`. For HTTP(S) sources, `headers` holds extra request header
    /// lines, each terminated by CRLF.
    pub fn open_with_headers(url: &str, headers: Option<&str>) -> Result<Self> {
        Self::open_interruptible(url, headers, |_| {})
    }
    /// Register the interrupt before opening or probing a potentially slow source.
    pub fn open_interruptible(
        url: &str,
        headers: Option<&str>,
        register: impl FnOnce(Interrupt),
    ) -> Result<Self> {
        let url = CString::new(url)?;
        let headers = headers.map(CString::new).transpose()?;
        let ptr =
            NonNull::new(unsafe { ffi::video_alloc() }).context("source allocation failed")?;
        let s = Self(Arc::new(SourceHandle(ptr)));
        register(s.interrupt());
        let headers_ptr = headers.as_ref().map_or(ptr::null(), |h| h.as_ptr());
        check(unsafe { ffi::video_open(ptr.as_ptr(), url.as_ptr(), headers_ptr) })
            .context("opening input")?;
        Ok(s)
    }
    pub fn interrupt(&self) -> Interrupt {
        Interrupt(Arc::downgrade(&self.0))
    }
    pub fn info(&self) -> MediaInfo {
        metadata::build_media_info(self.0.0)
    }
    /// Enable a second live variant until its first random-access packet.
    pub fn enable(&mut self, stream: i32) {
        unsafe { ffi::video_enable(self.0.0.as_ptr(), stream) }
    }
    pub fn select(&mut self, v: i32, a: i32, s: i32) {
        unsafe { ffi::video_select(self.0.0.as_ptr(), v, a, s) }
    }
    pub fn reset_io(&mut self) {
        unsafe { ffi::video_reset_io(self.0.0.as_ptr()) }
    }
    pub fn seek(&mut self, us: i64) -> Result<()> {
        check(unsafe { ffi::video_seek(self.0.0.as_ptr(), us) })?;
        Ok(())
    }
    /// Seek with a freshly initialized video decoder. Restore active embedded
    /// cues when the local demuxer supports subtitle preroll.
    pub fn seek_video(&mut self, decoder: &mut Decoder, us: i64) -> Result<()> {
        if decoder.sub >= 0 {
            unsafe { ffi::video_preroll(self.0.0.as_ptr(), decoder.raw.as_ptr(), decoder.sub, us) }
        }
        self.seek(us)
    }
    fn read_into(&mut self, raw: &mut AvPacket) -> Result<Option<ffi::RawPacketMeta>> {
        let mut meta = ffi::RawPacketMeta::default();
        let got = check(unsafe {
            ffi::video_read_packet(self.0.0.as_ptr(), raw.as_mut_ptr(), &mut meta)
        })?;
        Ok((got != 0).then_some(meta))
    }
    pub fn read(&mut self) -> Result<Option<Packet>> {
        let mut raw = AvPacket::alloc()?;
        let Some(meta) = self.read_into(&mut raw)? else {
            return Ok(None);
        };
        Ok(Some(Packet::from_raw(raw, meta)))
    }
    pub fn video(&self, id: i32, subtitle: i32, device: Option<Arc<Device>>) -> Result<Decoder> {
        self.decoder(id, subtitle, device, None, None, 0)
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
            decoder: self.decoder(id, -1, device, None, None, threads)?,
            held: None,
        })
    }
    pub fn with_subtitles(
        &self,
        id: i32,
        path: &str,
        device: Option<Arc<Device>>,
    ) -> Result<Decoder> {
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
        let mut d = self.decoder(id, track, device, None, Some(&subs), 0)?;
        let mut raw = AvPacket::alloc()?;
        while let Some(meta) = subs.read_into(&mut raw)? {
            if meta.stream == track {
                unsafe { ffi::video_sub(d.raw.as_ptr(), raw.as_mut_ptr()) };
            }
            raw.unref();
        }
        d.sub = -1;
        Ok(d)
    }
    pub fn audio(&self, id: i32, rate: u32, channels: u16) -> Result<Decoder> {
        ensure!(rate > 0 && channels > 0, "invalid output format");
        self.decoder(id, -1, None, Some((rate, channels)), None, 0)
    }
    fn has_track(&self, id: i32, kind: Kind) -> bool {
        metadata::has_track(self.0.0, id, kind)
    }
    fn decoder(
        &self,
        id: i32,
        sub: i32,
        device: Option<Arc<Device>>,
        audio: Option<(u32, u16)>,
        sidecar: Option<&Self>,
        thumbnail_threads: u16,
    ) -> Result<Decoder> {
        let (rate, channels) = audio.unwrap_or_default();
        let kind = if rate == 0 { Kind::Video } else { Kind::Audio };
        ensure!(self.has_track(id, kind), "invalid {kind:?} track {id}");
        ensure!(
            sub < 0 || sidecar.unwrap_or(self).has_track(sub, Kind::Subtitle),
            "invalid subtitle track"
        );
        let raw = NonNull::new(unsafe {
            ffi::video_decoder(
                self.0.0.as_ptr(),
                id,
                sub,
                device.as_ref().map_or(ptr::null_mut(), |d| d.raw.as_ptr()),
                rate as _,
                channels as _,
                sidecar.map_or(ptr::null_mut(), |s| s.0.0.as_ptr()),
                thumbnail_threads.into(),
            )
        })
        .with_context(|| format!("cannot initialize decoder for stream {id}"))?;
        Ok(Decoder {
            raw,
            device,
            pool: Arc::default(),
            out: Output::default(),
            audio: rate > 0,
            valid: false,
            stream: id,
            sub,
        })
    }
}

/// Single-owner decoder with one retained picture and one lookahead picture.
pub struct ThumbnailVideo {
    decoder: Decoder,
    held: Option<Output>,
}
// As for Decoder, the video output metadata is private to the decoding thread.
unsafe impl Send for ThumbnailVideo {}
impl ThumbnailVideo {
    pub fn flush(&mut self) {
        self.held = None;
        self.decoder.flush(false);
    }
    pub fn send(&mut self, packet: Option<&mut Packet>) -> Result<()> {
        self.decoder.send(packet)
    }
    pub fn receive(&mut self) -> Result<Option<i64>> {
        self.decoder.receive()
    }
    pub fn hold(&mut self) -> Result<()> {
        ensure!(self.decoder.valid, "no decoded picture");
        self.held = Some(self.decoder.out);
        self.decoder.valid = false;
        // SAFETY: only thumbnail_video constructs this type, with both frames allocated.
        unsafe { ffi::video_swap_picture(self.decoder.raw.as_ptr()) };
        Ok(())
    }
    /// Render the held picture without consuming the lookahead or copying input pixels.
    pub fn render(&mut self, size: (u32, u32)) -> Result<Frame> {
        let d = &mut self.decoder;
        let held = self.held.context("no held picture")?;
        let next = std::mem::replace(&mut d.out, held);
        let valid = std::mem::replace(&mut d.valid, true);
        unsafe { ffi::video_swap_picture(d.raw.as_ptr()) };
        let result = d.render_at(false, 0, Some(size));
        unsafe { ffi::video_swap_picture(d.raw.as_ptr()) };
        d.out = next;
        d.valid = valid;
        result
    }
}

pub struct Decoder {
    raw: NonNull<NativeDecoder>,
    device: Option<Arc<Device>>,
    pool: Arc<Slots>,
    out: Output,
    audio: bool,
    valid: bool,
    stream: i32,
    sub: i32,
}
// A decoder and its renderer are exclusively owned by one worker.
unsafe impl Send for Decoder {}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { ffi::video_decoder_free(self.raw.as_ptr()) }
    }
}
impl Decoder {
    pub fn flush(&mut self, flush_subs: bool) {
        self.valid = false;
        unsafe { ffi::video_decoder_flush(self.raw.as_ptr(), i32::from(flush_subs)) }
    }
    pub fn send(&mut self, pkt: Option<&mut Packet>) -> Result<()> {
        if let Some(p) = pkt {
            if p.stream == self.sub {
                unsafe { ffi::video_sub(self.raw.as_ptr(), p.as_mut_ptr()) };
                return Ok(());
            }
            ensure!(p.stream == self.stream, "wrong decoder");
            check(unsafe { ffi::video_send(self.raw.as_ptr(), p.as_mut_ptr()) })?;
        } else {
            check(unsafe { ffi::video_send(self.raw.as_ptr(), ptr::null_mut()) })?;
        }
        Ok(())
    }
    pub fn receive(&mut self) -> Result<Option<i64>> {
        self.valid = false;
        self.out = Output::default();
        self.valid = check(unsafe { ffi::video_receive(self.raw.as_ptr(), &mut self.out) })? != 0;
        Ok(self.valid.then_some(self.out.pts))
    }
    pub fn audio(&mut self) -> Result<(i64, Vec<f32>)> {
        ensure!(self.valid && self.audio, "no audio frame");
        self.valid = false;
        check(unsafe { ffi::video_audio(self.raw.as_ptr(), &mut self.out) })?;
        let data = unsafe {
            std::slice::from_raw_parts(self.out.pixels.cast::<f32>(), self.out.samples as usize)
        };
        Ok((self.out.pts, data.to_vec()))
    }
    pub fn frame_duration(&self) -> i64 {
        self.out.duration
    }
    pub fn render(&mut self, hdr: bool, delay: i64) -> Result<Frame> {
        self.render_at(hdr, delay, None)
    }
    /// Scale to the host's content box before rasterizing subtitles.
    pub fn render_at(&mut self, hdr: bool, delay: i64, size: Option<(u32, u32)>) -> Result<Frame> {
        ensure!(self.valid && !self.audio, "no video frame");
        self.valid = false;
        let o = &mut self.out;
        if let Some((w, h)) = size {
            validate_size(w, h)?;
            o.width = w as i32;
            o.height = h as i32;
        }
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
            width: o.width as _,
            height: o.height as _,
            hardware: o.hardware != 0,
            pixels: Pixels::Rgba(Vec::new()),
            pass_ns: 0,
            mask_bytes: 0,
            upload_bytes: 0,
            download_bytes: 0,
        };
        if let Some(device) = &self.device {
            let mut slot = self.pool.lock().unwrap().pop().unwrap_or_else(|| Slot {
                raw: ptr::null_mut(),
                device: device.clone(),
            });
            if unsafe {
                ffi::video_render_gpu(self.raw.as_ptr(), o, &mut slot.raw, hdr as _, delay)
            } >= 0
            {
                out.pixels = Pixels::Gpu(GpuFrame {
                    slot: Some(slot),
                    pool: Arc::downgrade(&self.pool),
                    image: o.image,
                    sem: o.sem,
                    value: o.value,
                    hdr,
                    size: (out.width, out.height),
                });
                out.pass_ns = o.pass_ns;
                out.mask_bytes = o.mask_bytes;
                out.upload_bytes = o.upload_bytes;
                return Ok(out);
            }
        }
        let len = check(unsafe { ffi::video_rgba_size(o) })? as usize;
        // Leave padding for SIMD stores at the end of the last row.
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(len + 64)?;
        // SAFETY: video_rgba_size uses this output's packed RGBA stride.
        // The native renderer retains no pointer and only succeeds after
        // sws_scale writes every row. Never expose the trailing padding.
        unsafe {
            check(ffi::video_render_rgba(
                self.raw.as_ptr(),
                o,
                rgba.as_mut_ptr(),
                delay,
            ))?;
            rgba.set_len(len);
        }
        out.download_bytes = o.download_bytes;
        out.upload_bytes = len as u64;
        out.pixels = Pixels::Rgba(rgba);
        Ok(out)
    }
}

pub fn validate_size(w: u32, h: u32) -> Result<()> {
    ensure!(
        (1..=16384).contains(&w) && (1..=16384).contains(&h),
        "output dimensions must be in 1..=16384"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averror_invaliddata_matches_ffmpeg_runtime() {
        let mut buf = [0 as c_char; 128];
        let rc = unsafe { ffi::av_strerror(AVERROR_INVALIDDATA, buf.as_mut_ptr(), buf.len()) };
        assert_eq!(rc, 0, "FFmpeg should recognize AVERROR_INVALIDDATA");
        let msg = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
        assert!(
            msg.to_ascii_lowercase().contains("invalid data"),
            "unexpected av_strerror output: {msg}"
        );
        let err = check(AVERROR_INVALIDDATA).unwrap_err();
        assert!(err.is::<InvalidData>());
    }

    #[test]
    fn packet_layout_and_niche_optimization() {
        eprintln!(
            "size_of::<Packet>() = {}, size_of::<Option<Packet>>() = {}",
            std::mem::size_of::<Packet>(),
            std::mem::size_of::<Option<Packet>>()
        );
        assert_eq!(
            std::mem::size_of::<Option<Packet>>(),
            std::mem::size_of::<Packet>()
        );
    }
}
