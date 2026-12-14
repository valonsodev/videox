//! Internal ownership boundary for FFmpeg, libass and libplacebo.
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr,
    sync::{Arc, Mutex, Weak},
};
type Ptr = *mut c_void;
#[repr(C)]
#[derive(Default)]
struct Info {
    id: i32,
    kind: i32,
    width: i32,
    height: i32,
    depth: i32,
    primaries: i32,
    transfer: i32,
    matrix: i32,
    range: i32,
    sar_num: i32,
    sar_den: i32,
    rotation: i32,
    start: i64,
    duration: i64,
    bitrate: i64,
    name: *const c_char,
    language: *const c_char,
    title: *const c_char,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Output {
    width: i32,
    height: i32,
    hardware: i32,
    pts: i64,
    duration: i64,
    image: u64,
    sem: u64,
    value: u64,
    pass_ns: u64,
    mask_bytes: u64,
    upload_bytes: u64,
    download_bytes: u64,
    pixels: *const u8,
    samples: i32,
    decoder: i32,
    depth: i32,
    primaries: i32,
    transfer: i32,
    matrix: i32,
    range: i32,
}
unsafe extern "C" {
    fn av_strerror(code: i32, msg: *mut c_char, len: usize) -> i32;
    #[cfg(not(any(windows, target_os = "macos")))]
    fn video_device_new(
        instance: u64,
        physical: u64,
        extensions: *const *const c_char,
        count: i32,
        features: *const c_void,
        out: *mut u64,
        family: *mut u32,
    ) -> Ptr;
    #[cfg(any(windows, target_os = "macos"))]
    fn video_platform_new(device: Ptr, queue: Ptr) -> Ptr;
    #[cfg(not(any(windows, target_os = "macos")))]
    fn video_device_wait_idle(d: Ptr) -> i32;
    #[cfg(not(any(windows, target_os = "macos")))]
    fn video_host_queue(d: Ptr) -> u32;
    #[cfg(not(any(windows, target_os = "macos")))]
    fn video_internal_sync(d: Ptr) -> i32;
    fn video_device_free(d: Ptr);
    fn video_slot_free(d: Ptr, s: Ptr);
    fn video_alloc() -> Ptr;
    fn video_abort(s: Ptr, flag: i32);
    fn video_open(s: Ptr, url: *const c_char, headers: *const c_char) -> i32;
    fn video_close(s: Ptr);
    fn video_info(s: Ptr, i: i32, out: *mut Info) -> i32;
    fn video_enable(s: Ptr, stream: i32);
    fn video_select(s: Ptr, v: i32, a: i32, sub: i32);
    fn video_reset_io(s: Ptr);
    fn video_seek(s: Ptr, us: i64) -> i32;
    fn video_preroll(s: Ptr, d: Ptr, sub: i32, us: i64);
    fn video_read(
        s: Ptr,
        out: *mut Ptr,
        size: *mut i32,
        duration: *mut i64,
        key: *mut i32,
        pts: *mut i64,
    ) -> i32;
    fn av_packet_clone(p: Ptr) -> Ptr;
    fn video_packet_free(p: Ptr);
    fn video_packet_position(p: Ptr) -> i64;
    fn video_decoder(
        s: Ptr,
        stream: i32,
        sub: i32,
        device: Ptr,
        rate: i32,
        channels: i32,
        sidecar: Ptr,
        thumbnail_threads: i32,
    ) -> Ptr;
    fn video_swap_picture(d: Ptr);
    fn video_decoder_flush(d: Ptr, flush_subs: i32);
    fn video_decoder_free(d: Ptr);
    fn video_invalid_data(code: i32) -> i32;
    fn video_send(d: Ptr, p: Ptr) -> i32;
    fn video_sub(d: Ptr, p: Ptr);
    fn video_receive(d: Ptr, o: *mut Output) -> i32;
    fn video_audio(d: Ptr, o: *mut Output) -> i32;
    fn video_rgba_size(o: *const Output) -> i32;
    fn video_render_rgba(d: Ptr, o: *mut Output, rgba: *mut u8, delay: i64) -> i32;
    fn video_render_gpu(d: Ptr, o: *mut Output, slot: *mut Ptr, hdr: i32, delay: i64) -> i32;
}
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
        if unsafe { video_invalid_data(n) } != 0 {
            return Err(InvalidData.into());
        }
        let mut buf = [0; 128];
        unsafe {
            av_strerror(n, buf.as_mut_ptr(), buf.len());
            bail!("{}", CStr::from_ptr(buf.as_ptr()).to_string_lossy())
        }
    }
    Ok(n)
}

pub struct Device {
    raw: Ptr,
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
        let raw = unsafe {
            video_device_new(
                instance,
                physical,
                extensions.as_ptr(),
                extensions.len() as _,
                features,
                &mut handle,
                &mut family,
            )
        };
        ensure!(
            !raw.is_null(),
            "no compatible Vulkan video device or safely synchronized graphics queue"
        );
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
        device: Ptr,
        queue: Ptr,
        owner: impl Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        let raw = unsafe { video_platform_new(device, queue) };
        ensure!(!raw.is_null(), "native video initialization failed");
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
        unsafe { video_device_wait_idle(self.raw) }
    }
    pub fn handle(&self) -> u64 {
        self.handle
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn host_queue(&self) -> u32 {
        unsafe { video_host_queue(self.raw) }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn internally_synchronized(&self) -> bool {
        unsafe { video_internal_sync(self.raw) != 0 }
    }
    pub fn family(&self) -> u32 {
        self.family
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe { video_device_free(self.raw) }
    }
}

struct Slot {
    raw: Ptr,
    device: Arc<Device>,
}
// Each slot has a single owner or lives in the locked free list.
unsafe impl Send for Slot {}
unsafe impl Sync for Slot {}
impl Drop for Slot {
    fn drop(&mut self) {
        unsafe { video_slot_free(self.device.raw, self.raw) }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderKind {
    Software,
    VulkanVideo,
    Nvdec,
    Vaapi,
    D3d11va,
    VideoToolbox,
}

/// Original bit depth and FFmpeg colour identifiers, before conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceColor {
    pub depth: i32,
    pub primaries: i32,
    pub transfer: i32,
    pub matrix: i32,
    pub range: i32,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Subtitle,
    Attachment,
    Chapter,
    Other,
}
impl Kind {
    fn from_native(kind: i32) -> Self {
        match kind {
            0 => Self::Video,
            1 => Self::Audio,
            3 => Self::Subtitle,
            4 => Self::Attachment,
            100 => Self::Chapter,
            _ => Self::Other,
        }
    }
}
#[derive(Debug, Clone)]
pub struct Track {
    pub id: i32,
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub sar_num: i32,
    pub sar_den: i32,
    pub rotation: i32,
    pub depth: i32,
    pub primaries: i32,
    pub transfer: i32,
    pub matrix: i32,
    pub range: i32,
    pub start: i64,
    pub duration: i64,
    pub bitrate: i64,
    pub codec: String,
    pub language: String,
    pub title: String,
}
impl Track {
    /// Display aspect ratio accounting for sample aspect ratio (SAR) and rotation metadata.
    pub fn display_aspect(&self) -> Option<f32> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let sar = if self.sar_num > 0 && self.sar_den > 0 {
            self.sar_num as f32 / self.sar_den as f32
        } else {
            1.0
        };
        let aspect = (self.width as f32 * sar) / self.height as f32;
        Some(if self.rotation % 180 != 0 {
            1.0 / aspect
        } else {
            aspect
        })
    }
}
#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub title: String,
    pub format: String,
    pub duration: Option<i64>,
    pub seekable: bool,
    pub tracks: Vec<Track>,
    pub chapters: Vec<Track>,
}
impl MediaInfo {
    pub fn first(&self, kind: Kind) -> Option<i32> {
        self.tracks.iter().find(|t| t.kind == kind).map(|t| t.id)
    }
}
struct SourceHandle(Ptr);
// Only the atomic interrupt flag can be accessed by another thread.
unsafe impl Send for SourceHandle {}
unsafe impl Sync for SourceHandle {}
impl Drop for SourceHandle {
    fn drop(&mut self) {
        unsafe { video_close(self.0) }
    }
}
#[derive(Clone)]
pub struct Interrupt(Weak<SourceHandle>);
impl Interrupt {
    pub fn set(&self, flag: bool) {
        if let Some(s) = self.0.upgrade() {
            unsafe { video_abort(s.0, flag as _) }
        }
    }
}
pub struct Source(Arc<SourceHandle>);
pub struct Packet {
    raw: Ptr,
    pub stream: i32,
    pub size: usize,
    pub duration: i64,
    pub key: bool,
    /// Stream presentation time relative to the source origin, in microseconds.
    pub pts: Option<i64>,
}
impl Packet {
    /// Byte offset in the input, when reported by the demuxer.
    pub fn position(&self) -> Option<u64> {
        u64::try_from(unsafe { video_packet_position(self.raw) }).ok()
    }

    /// Retain the compressed packet payload without borrowing the demuxer.
    pub fn try_clone(&self) -> Option<Self> {
        // SAFETY: av_packet_clone reads a live packet and creates an independently
        // releasable header sharing the reference-counted compressed data.
        let raw = unsafe { av_packet_clone(self.raw) };
        (!raw.is_null()).then(|| Self { raw, ..*self })
    }
}
// Packets move into a single decoder worker.
unsafe impl Send for Packet {}
impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { video_packet_free(self.raw) }
    }
}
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
        let ptr = unsafe { video_alloc() };
        ensure!(!ptr.is_null(), "source allocation failed");
        let s = Self(Arc::new(SourceHandle(ptr)));
        register(s.interrupt());
        let headers_ptr = headers.as_ref().map_or(std::ptr::null(), |h| h.as_ptr());
        check(unsafe { video_open(ptr, url.as_ptr(), headers_ptr) }).context("opening input")?;
        Ok(s)
    }
    pub fn interrupt(&self) -> Interrupt {
        Interrupt(Arc::downgrade(&self.0))
    }
    pub fn info(&self) -> MediaInfo {
        let string = |s: *const c_char| {
            if s.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
            }
        };
        let mut i = Info::default();
        unsafe { video_info(self.0.0, -1, &mut i) };
        let mut info = MediaInfo {
            title: string(i.title),
            format: string(i.name),
            duration: (i.duration > 0).then_some(i.duration),
            seekable: i.id != 0,
            tracks: vec![],
            chapters: vec![],
        };
        for id in 0.. {
            if unsafe { video_info(self.0.0, id, &mut i) } == 0 {
                break;
            }
            let kind = Kind::from_native(i.kind);
            let t = Track {
                id: i.id,
                kind,
                width: i.width as _,
                height: i.height as _,
                sar_num: i.sar_num,
                sar_den: i.sar_den,
                rotation: i.rotation,
                depth: i.depth,
                primaries: i.primaries,
                transfer: i.transfer,
                matrix: i.matrix,
                range: i.range,
                start: i.start,
                duration: i.duration,
                bitrate: i.bitrate,
                codec: string(i.name),
                language: string(i.language),
                title: string(i.title),
            };
            if kind == Kind::Chapter {
                info.chapters.push(t)
            } else {
                info.tracks.push(t)
            }
        }
        info
    }
    /// Enable a second live variant until its first random-access packet.
    pub fn enable(&mut self, stream: i32) {
        unsafe { video_enable(self.0.0, stream) }
    }
    pub fn select(&mut self, v: i32, a: i32, s: i32) {
        unsafe { video_select(self.0.0, v, a, s) }
    }
    pub fn reset_io(&mut self) {
        unsafe { video_reset_io(self.0.0) }
    }
    pub fn seek(&mut self, us: i64) -> Result<()> {
        check(unsafe { video_seek(self.0.0, us) })?;
        Ok(())
    }
    /// Seek with a freshly initialized video decoder. Restore active embedded
    /// cues when the local demuxer supports subtitle preroll.
    pub fn seek_video(&mut self, decoder: &mut Decoder, us: i64) -> Result<()> {
        if decoder.sub >= 0 {
            unsafe { video_preroll(self.0.0, decoder.raw, decoder.sub, us) }
        }
        self.seek(us)
    }
    pub fn read(&mut self) -> Result<Option<Packet>> {
        let (mut raw, mut size) = (ptr::null_mut(), 0);
        let (mut duration, mut key, mut pts) = (0, 0, 0);
        let stream = unsafe {
            video_read(
                self.0.0,
                &mut raw,
                &mut size,
                &mut duration,
                &mut key,
                &mut pts,
            )
        };
        if stream == 0 {
            return Ok(None);
        }
        check(stream)?;
        Ok(Some(Packet {
            raw,
            stream: stream - 1,
            size: size as usize,
            duration,
            key: key != 0,
            pts: (pts != i64::MIN).then_some(pts),
        }))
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
        while let Some(p) = subs.read()? {
            if p.stream == track {
                unsafe { video_sub(d.raw, p.raw) }
            }
        }
        d.sub = -1;
        Ok(d)
    }
    pub fn audio(&self, id: i32, rate: u32, channels: u16) -> Result<Decoder> {
        ensure!(rate > 0 && channels > 0, "invalid output format");
        self.decoder(id, -1, None, Some((rate, channels)), None, 0)
    }
    // Stream IDs index the demuxer's stream table. Validate just the requested
    // entry without materializing track strings and chapters for every decoder.
    fn has_track(&self, id: i32, kind: Kind) -> bool {
        let mut info = Info::default();
        id >= 0
            && unsafe { video_info(self.0.0, id, &mut info) } != 0
            && Kind::from_native(info.kind) == kind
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
        let raw = unsafe {
            video_decoder(
                self.0.0,
                id,
                sub,
                device.as_ref().map_or(ptr::null_mut(), |d| d.raw),
                rate as _,
                channels as _,
                sidecar.map_or(ptr::null_mut(), |s| s.0.0),
                thumbnail_threads.into(),
            )
        };
        ensure!(!raw.is_null(), "cannot initialize decoder for stream {id}");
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
        unsafe { video_swap_picture(self.decoder.raw) };
        Ok(())
    }
    /// Render the held picture without consuming the lookahead or copying input pixels.
    pub fn render(&mut self, size: (u32, u32)) -> Result<Frame> {
        let d = &mut self.decoder;
        let held = self.held.context("no held picture")?;
        let next = std::mem::replace(&mut d.out, held);
        let valid = std::mem::replace(&mut d.valid, true);
        unsafe { video_swap_picture(d.raw) };
        let result = d.render_at(false, 0, Some(size));
        unsafe { video_swap_picture(d.raw) };
        d.out = next;
        d.valid = valid;
        result
    }
}

pub struct Decoder {
    raw: Ptr,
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
        unsafe { video_decoder_free(self.raw) }
    }
}
impl Decoder {
    pub fn flush(&mut self, flush_subs: bool) {
        self.valid = false;
        unsafe { video_decoder_flush(self.raw, i32::from(flush_subs)) }
    }
    pub fn send(&mut self, pkt: Option<&mut Packet>) -> Result<()> {
        if let Some(p) = &pkt {
            if p.stream == self.sub {
                unsafe { video_sub(self.raw, p.raw) };
                return Ok(());
            }
            ensure!(p.stream == self.stream, "wrong decoder");
        }
        check(unsafe { video_send(self.raw, pkt.map_or(ptr::null_mut(), |p| p.raw)) })?;
        Ok(())
    }
    pub fn receive(&mut self) -> Result<Option<i64>> {
        self.valid = false;
        self.out = Output::default();
        self.valid = check(unsafe { video_receive(self.raw, &mut self.out) })? != 0;
        Ok(self.valid.then_some(self.out.pts))
    }
    pub fn audio(&mut self) -> Result<(i64, Vec<f32>)> {
        ensure!(self.valid && self.audio, "no audio frame");
        self.valid = false;
        check(unsafe { video_audio(self.raw, &mut self.out) })?;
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
        let decoder = match o.decoder {
            1 => DecoderKind::VulkanVideo,
            2 => DecoderKind::Nvdec,
            3 => DecoderKind::Vaapi,
            4 => DecoderKind::D3d11va,
            5 => DecoderKind::VideoToolbox,
            _ => DecoderKind::Software,
        };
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
            if unsafe { video_render_gpu(self.raw, o, &mut slot.raw, hdr as _, delay) } >= 0 {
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
        let len = check(unsafe { video_rgba_size(o) })? as usize;
        // Leave padding for SIMD stores at the end of the last row.
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(len + 64)?;
        // SAFETY: video_rgba_size uses this output's packed RGBA stride.
        // The native renderer retains no pointer and only succeeds after
        // sws_scale writes every row. Never expose the trailing padding.
        unsafe {
            check(video_render_rgba(self.raw, o, rgba.as_mut_ptr(), delay))?;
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
