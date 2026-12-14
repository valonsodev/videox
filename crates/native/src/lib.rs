//! Internal ownership boundary for FFmpeg, libass and libplacebo.
//!
//! Raw FFI declarations remain crate-private:
//!
//! ```compile_fail,E0603
//! let _ = wgpu_video_native::ffi::av_packet_alloc;
//! ```

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

mod ffi;
mod metadata;
mod packet;

pub use metadata::{DecoderKind, Kind, MediaInfo, SourceColor, Track};
pub use packet::Packet;

use anyhow::{Context, Result, bail, ensure};
use ffi::{AVERROR_INVALIDDATA, NativeDecoder, NativeDevice, NativeSlot, NativeSource, Output};
use packet::AvPacket;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr::{self, NonNull},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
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

fn check(n: c_int) -> Result<c_int> {
    if n < 0 {
        if n == AVERROR_INVALIDDATA {
            return Err(InvalidData.into());
        }
        let mut buf = [0 as c_char; 128];
        // SAFETY: `buf` is a valid writable 128-byte buffer for `av_strerror`.
        // Forcing the last byte to NUL guarantees `CStr::from_ptr` stays in-bounds
        // even if `av_strerror` returns an unknown-error fallback.
        let msg = unsafe {
            ffi::av_strerror(n, buf.as_mut_ptr(), buf.len());
            buf[buf.len() - 1] = 0;
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        };
        bail!("{msg}");
    }
    Ok(n)
}

pub struct Device {
    raw: NonNull<NativeDevice>,
    handle: u64,
    family: u32,
    // Keep the host instance/device alive until after `video_device_free` runs in `Drop`.
    _owner: Box<dyn Send + Sync>,
}
// SAFETY: `NativeDevice` handles and metadata are immutable after initialization.
// Cross-thread queue/context access is synchronized by libplacebo/FFmpeg locks
// (Vulkan), D3D11 immediate-context lock + free-threaded D3D12 queue (Windows),
// and thread-safe `MTLCommandQueue`/`CIContext` (macOS).
unsafe impl Send for Device {}
// SAFETY: Shared `&Device` access only reads immutable fields or calls
// internally synchronized native operations (except `wait_idle`, which is `unsafe`
// and documents its host-queue exclusivity requirement).
unsafe impl Sync for Device {}
impl Device {
    /// # Safety
    /// - `instance` and `physical` must be valid, live Vulkan handles (`VkInstance`,
    ///   `VkPhysicalDevice`) from the same Vulkan instance.
    /// - Every pointer in `extensions` must be a valid NUL-terminated `'static` C string
    ///   naming an extension supported by `physical`.
    /// - `features` must point to a valid, properly chained `VkPhysicalDeviceFeatures2`
    ///   struct that remains readable for the duration of this call.
    /// - `owner` must keep `instance` (and any referenced Vulkan state) alive until dropped.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub unsafe fn new(
        instance: u64,
        physical: u64,
        extensions: &[*const c_char],
        features: *const c_void,
        owner: impl Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        ensure!(
            instance != 0 && physical != 0,
            "null Vulkan instance or physical device"
        );
        ensure!(!features.is_null(), "null Vulkan feature chain");
        ensure!(
            extensions.iter().all(|p| !p.is_null()),
            "null Vulkan extension name"
        );
        let count = c_int::try_from(extensions.len()).context("too many Vulkan extensions")?;
        let (mut handle, mut family) = (0u64, 0u32);
        // SAFETY: Non-null handles, feature chain, and extension pointers are verified
        // above; caller upholds Vulkan handle validity, `'static` extension strings,
        // `VkPhysicalDeviceFeatures2` layout, and `owner` lifetime.
        let raw = NonNull::new(unsafe {
            ffi::video_device_new(
                instance,
                physical,
                extensions.as_ptr(),
                count,
                features,
                &mut handle,
                &mut family,
            )
        })
        .context("no compatible Vulkan video device or safely synchronized graphics queue")?;
        ensure!(handle != 0, "native Vulkan device returned null handle");
        Ok(Arc::new(Self {
            raw,
            handle,
            family,
            _owner: Box::new(owner),
        }))
    }
    /// # Safety
    /// - On Windows, `device` must be a valid `ID3D12Device*` and `queue` must be its
    ///   matching `ID3D12CommandQueue*`.
    /// - On macOS, `device` must be a valid Objective-C `id<MTLDevice>` pointer.
    /// - `owner` must keep the host graphics device (and queue on Windows) alive until
    ///   dropped.
    #[cfg(any(windows, target_os = "macos"))]
    pub unsafe fn platform(
        device: *mut c_void,
        queue: *mut c_void,
        owner: impl Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        ensure!(!device.is_null(), "null native graphics device");
        #[cfg(windows)]
        ensure!(!queue.is_null(), "null native command queue");
        // SAFETY: Non-null pointers are verified above; caller guarantees valid host
        // graphics handles kept alive by `owner` until after `Device::drop`.
        let raw = NonNull::new(unsafe { ffi::video_platform_new(device, queue) })
            .context("native video initialization failed")?;
        Ok(Arc::new(Self {
            raw,
            handle: device.addr() as u64,
            family: 0,
            _owner: Box::new(owner),
        }))
    }
    /// # Safety
    /// The caller must hold exclusive access to the host Vulkan queue (matching
    /// `vkDeviceWaitIdle` external synchronization rules for the host queue).
    #[cfg(not(any(windows, target_os = "macos")))]
    pub unsafe fn wait_idle(&self) -> i32 {
        // SAFETY: `self.raw` is a live `NativeDevice`. Caller guarantees exclusive
        // host-queue access; `video_device_wait_idle` locks the native media queues
        // before invoking `vkDeviceWaitIdle`.
        unsafe { ffi::video_device_wait_idle(self.raw.as_ptr()) }
    }
    pub fn handle(&self) -> u64 {
        self.handle
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn host_queue(&self) -> u32 {
        // SAFETY: `self.raw` is a live `NativeDevice` and `host_queue` is immutable
        // after `video_device_new`.
        unsafe { ffi::video_host_queue(self.raw.as_ptr()) }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn internally_synchronized(&self) -> bool {
        // SAFETY: `self.raw` is a live `NativeDevice` and `flags` is immutable after
        // `video_device_new`.
        unsafe { ffi::video_internal_sync(self.raw.as_ptr()) != 0 }
    }
    pub fn family(&self) -> u32 {
        self.family
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `video_device_new` or `video_platform_new`
        // and is uniquely owned here. `Drop::drop` runs before fields drop, so
        // `self._owner` keeps the host graphics instance/device alive until after
        // `video_device_free` returns.
        unsafe { ffi::video_device_free(self.raw.as_ptr()) }
    }
}

struct Slot {
    raw: *mut NativeSlot,
    device: Arc<Device>,
}
// SAFETY: A `Slot` is uniquely owned by one `GpuFrame` or stored in the `Mutex`-guarded
// pool. `video_slot_free` is thread-safe on all backends (libplacebo Vulkan locks,
// COM `Release` on D3D11/D3D12, `CFRelease` on Metal), and `self.device` keeps the
// native device alive until after `Slot::drop`.
unsafe impl Send for Slot {}
// SAFETY: No `&Slot` operation reads, mutates, or dereferences `self.raw`; `self.raw`
// is only touched under exclusive `&mut self` (during render reuse or `Drop`).
unsafe impl Sync for Slot {}
impl Drop for Slot {
    fn drop(&mut self) {
        // SAFETY: `self.device` is alive until after `Drop::drop` finishes, `self.raw`
        // is either NULL or a `NativeSlot` created for `self.device`, and `video_slot_free`
        // safely ignores NULL.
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
        &self
            .slot
            .as_ref()
            .expect("GpuFrame slot always present before Drop")
            .device
    }
}
impl Drop for GpuFrame {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.upgrade()
            && let Ok(mut slots) = pool.lock()
            && slots.len() < 8
            && let Some(slot) = self.slot.take()
        {
            slots.push(slot);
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

/// Callback invoked from FFmpeg's `AVIOInterruptCB` and `media.c` seek/preroll loops.
///
/// # Safety
/// `ctx` must be either NULL or a pointer obtained from `Arc::as_ptr` on an
/// `Arc<AtomicBool>` that remains alive for the duration of this call.
unsafe extern "C" fn source_is_aborted(ctx: *const c_void) -> c_int {
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: Caller (`media.c`) passes the `abort_ctx` pointer registered by
    // `UnopenedSource`/`Source`, which keeps the backing `Arc<AtomicBool>` alive
    // until after `video_close` finishes all FFmpeg callbacks.
    let flag = unsafe { &*ctx.cast::<AtomicBool>() };
    c_int::from(flag.load(Ordering::Acquire))
}

/// Cross-thread cancellation handle for a [`Source`].
///
/// Setting the interrupt flag only updates a shared atomic boolean and never
/// retains or closes the underlying FFmpeg `AVFormatContext`.
#[derive(Clone)]
pub struct Interrupt(Weak<AtomicBool>);
impl Interrupt {
    pub fn set(&self, flag: bool) {
        if let Some(abort) = self.0.upgrade() {
            abort.store(flag, Ordering::Release);
        }
    }
}

/// RAII guard for a `NativeSource` between `video_alloc` and a successful `video_open`.
/// Ensures no `Source` value can ever exist with an unopened (`fmt == NULL`) context.
struct UnopenedSource {
    raw: Option<NonNull<NativeSource>>,
    abort: Arc<AtomicBool>,
}
impl UnopenedSource {
    fn alloc() -> Result<Self> {
        let abort = Arc::new(AtomicBool::new(false));
        // SAFETY: `source_is_aborted` matches `VideoAbortCb` and `Arc::as_ptr(&abort)`
        // points to a heap-allocated `AtomicBool` kept alive by `self.abort` until
        // after `video_close` finishes.
        let raw = NonNull::new(unsafe {
            ffi::video_alloc(source_is_aborted, Arc::as_ptr(&abort).cast::<c_void>())
        })
        .context("source allocation failed")?;
        Ok(Self {
            raw: Some(raw),
            abort,
        })
    }

    fn as_ptr(&self) -> *mut NativeSource {
        self.raw
            .expect("UnopenedSource raw handle still owned")
            .as_ptr()
    }

    fn interrupt(&self) -> Interrupt {
        Interrupt(Arc::downgrade(&self.abort))
    }

    fn into_opened(mut self) -> Source {
        let raw = self
            .raw
            .take()
            .expect("UnopenedSource raw handle still owned");
        Source {
            raw,
            abort: Arc::clone(&self.abort),
        }
    }
}
impl Drop for UnopenedSource {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            // SAFETY: `raw` was allocated by `video_alloc` and was not transferred to
            // `Source`. `Drop::drop` runs before `self.abort` drops, so `abort_ctx`
            // remains valid throughout `video_close`.
            unsafe { ffi::video_close(raw.as_ptr()) };
        }
    }
}

/// Owned, opened media demuxer (`AVFormatContext`).
///
/// `Source` is `Send` (may be moved to a demuxer worker) and `!Sync` (FFmpeg's
/// `AVFormatContext` is not safe for concurrent shared access; use [`Interrupt`]
/// for cross-thread cancellation):
///
/// ```compile_fail,E0277
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<wgpu_video_native::Source>();
/// ```
pub struct Source {
    raw: NonNull<NativeSource>,
    // Kept alive until after `video_close` finishes in `Drop`.
    abort: Arc<AtomicBool>,
}
// SAFETY: `Source` has exclusive ownership of `self.raw` (`!Sync`, `!Clone`), so
// moving it between threads transfers all `AVFormatContext` access cleanly.
// `self.abort` is a heap-allocated `Arc<AtomicBool>` whose address stays stable
// across moves and outlives `video_close`.
unsafe impl Send for Source {}
impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was allocated by `video_alloc` and is uniquely owned by
        // `self`. `Drop::drop` runs before fields drop, so `self.abort` remains alive
        // throughout `video_close` while FFmpeg tears down I/O.
        unsafe { ffi::video_close(self.raw.as_ptr()) };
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
        let pending = UnopenedSource::alloc()?;
        register(pending.interrupt());
        let headers_ptr = headers.as_ref().map_or(ptr::null(), |h| h.as_ptr());
        // SAFETY: `pending` owns a freshly allocated, unopened `NativeSource`, `url` is
        // a valid NUL-terminated C string, and `headers_ptr` is either NULL or a valid
        // NUL-terminated C string for the duration of `video_open`.
        check(unsafe { ffi::video_open(pending.as_ptr(), url.as_ptr(), headers_ptr) })
            .context("opening input")?;
        Ok(pending.into_opened())
    }
    pub fn interrupt(&self) -> Interrupt {
        Interrupt(Arc::downgrade(&self.abort))
    }
    pub(crate) fn query_info(&self, index: c_int, out: &mut ffi::RawInfo) -> bool {
        // SAFETY: Every `Source` is successfully opened (`fmt != NULL`) and `!Sync`, so
        // no concurrent thread accesses `AVFormatContext` during `video_info`. `out` is
        // a valid writable `RawInfo`.
        unsafe { ffi::video_info(self.raw.as_ptr(), index, out) != 0 }
    }
    pub fn info(&self) -> MediaInfo {
        metadata::build_media_info(self)
    }
    /// Enable a second live variant until its first random-access packet.
    pub fn enable(&mut self, stream: i32) {
        // SAFETY: `self.raw` is a live opened `NativeSource` borrowed exclusively.
        unsafe { ffi::video_enable(self.raw.as_ptr(), stream) }
    }
    pub fn select(&mut self, v: i32, a: i32, s: i32) {
        // SAFETY: `self.raw` is a live opened `NativeSource` borrowed exclusively.
        unsafe { ffi::video_select(self.raw.as_ptr(), v, a, s) }
    }
    pub fn reset_io(&mut self) {
        // SAFETY: `self.raw` is a live opened `NativeSource` borrowed exclusively.
        unsafe { ffi::video_reset_io(self.raw.as_ptr()) }
    }
    pub fn seek(&mut self, us: i64) -> Result<()> {
        // SAFETY: `self.raw` is a live opened `NativeSource` borrowed exclusively.
        check(unsafe { ffi::video_seek(self.raw.as_ptr(), us) })?;
        Ok(())
    }
    /// Seek with a freshly initialized video decoder. Restore active embedded
    /// cues when the local demuxer supports subtitle preroll.
    pub fn seek_video(&mut self, decoder: &mut Decoder, us: i64) -> Result<()> {
        if decoder.sub >= 0 {
            // SAFETY: Both `self.raw` (opened `NativeSource`) and `decoder.raw` (live
            // `NativeDecoder`) are borrowed exclusively for the duration of `video_preroll`.
            unsafe { ffi::video_preroll(self.raw.as_ptr(), decoder.raw.as_ptr(), decoder.sub, us) }
        }
        self.seek(us)
    }
    fn read_into(&mut self, raw: &mut AvPacket) -> Result<Option<ffi::RawPacketMeta>> {
        let mut meta = ffi::RawPacketMeta::default();
        // SAFETY: `self.raw` is a live opened `NativeSource`, `raw` is a valid uniquely
        // owned `AVPacket`, and `meta` is a valid writable `RawPacketMeta`.
        let got = check(unsafe {
            ffi::video_read_packet(self.raw.as_ptr(), raw.as_mut_ptr(), &mut meta)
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
                // SAFETY: `d.raw` is an exclusively owned `NativeDecoder` and `raw` is a
                // valid populated `AVPacket` borrowed immutably by `video_sub`.
                unsafe { ffi::video_sub(d.raw.as_ptr(), raw.as_ptr()) };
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
        metadata::has_track(self, id, kind)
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
        let rate_c = c_int::try_from(rate).context("audio sample rate out of range")?;
        let channels_c = c_int::from(channels);
        let kind = if rate == 0 { Kind::Video } else { Kind::Audio };
        ensure!(self.has_track(id, kind), "invalid {kind:?} track {id}");
        ensure!(
            sub < 0 || sidecar.unwrap_or(self).has_track(sub, Kind::Subtitle),
            "invalid subtitle track"
        );
        // SAFETY: `self` (and `sidecar`, if present) are live opened `NativeSource`s
        // (`!Sync`, no concurrent mutation). If `device` is `Some`, its `Arc<Device>`
        // is stored inside the returned `Decoder` and outlives `video_decoder_free`.
        // Stream indices and audio parameters are validated above.
        let raw = NonNull::new(unsafe {
            ffi::video_decoder(
                self.raw.as_ptr(),
                id,
                sub,
                device.as_ref().map_or(ptr::null_mut(), |d| d.raw.as_ptr()),
                rate_c,
                channels_c,
                sidecar.map_or(ptr::null_mut(), |s| s.raw.as_ptr()),
                c_int::from(thumbnail_threads),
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
///
/// `ThumbnailVideo` is `Send` and `!Sync`:
///
/// ```compile_fail,E0277
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<wgpu_video_native::ThumbnailVideo>();
/// ```
pub struct ThumbnailVideo {
    decoder: Decoder,
    held: Option<Output>,
}
// SAFETY: `ThumbnailVideo` exclusively owns its `Decoder` (`Send`, `!Sync`) and
// video-only `Output` metadata (`held.pixels` is never populated for video).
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
        // SAFETY: Only `Source::thumbnail_video` (with `threads > 0`) constructs
        // `ThumbnailVideo`, so `media.c` allocated both `frame` and `held` `AVFrame`s.
        unsafe { ffi::video_swap_picture(self.decoder.raw.as_ptr()) };
        Ok(())
    }
    /// Render the held picture without consuming the lookahead or copying input pixels.
    pub fn render(&mut self, size: (u32, u32)) -> Result<Frame> {
        /// Restores the swapped `AVFrame` headers and lookahead metadata even on unwind.
        struct SwapGuard<'a> {
            decoder: &'a mut Decoder,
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

/// Exclusive single-thread media decoder (`AVCodecContext` + optional libass/libplacebo state).
///
/// `Decoder` is `Send` and `!Sync`:
///
/// ```compile_fail,E0277
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<wgpu_video_native::Decoder>();
/// ```
pub struct Decoder {
    raw: NonNull<NativeDecoder>,
    // Retained until after `video_decoder_free` runs in `Drop`.
    device: Option<Arc<Device>>,
    pool: Arc<Slots>,
    out: Output,
    audio: bool,
    valid: bool,
    stream: i32,
    sub: i32,
}
// SAFETY: A `Decoder` and its FFmpeg/libass/libplacebo renderer are exclusively owned
// by one thread (`!Sync`), and `self.device` (`Arc<Device>`) is `Send + Sync`.
unsafe impl Send for Decoder {}
impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `video_decoder` and is uniquely owned here.
        // `Drop::drop` runs before fields drop, so `self.device` remains alive throughout
        // `video_decoder_free`.
        unsafe { ffi::video_decoder_free(self.raw.as_ptr()) }
    }
}
impl Decoder {
    pub fn flush(&mut self, flush_subs: bool) {
        self.valid = false;
        // SAFETY: `self.raw` is a live `NativeDecoder` borrowed exclusively.
        unsafe { ffi::video_decoder_flush(self.raw.as_ptr(), c_int::from(flush_subs)) }
    }
    pub fn send(&mut self, pkt: Option<&mut Packet>) -> Result<()> {
        if let Some(p) = pkt {
            if p.stream == self.sub {
                // SAFETY: `self.raw` is borrowed exclusively and `p.as_ptr()` points to
                // a valid `AVPacket` read-only for the duration of `video_sub`.
                unsafe { ffi::video_sub(self.raw.as_ptr(), p.as_ptr()) };
                return Ok(());
            }
            ensure!(p.stream == self.stream, "wrong decoder");
            // SAFETY: `self.raw` is borrowed exclusively and `p.as_ptr()` points to
            // a valid `AVPacket` read-only for the duration of `video_send`.
            check(unsafe { ffi::video_send(self.raw.as_ptr(), p.as_ptr()) })?;
        } else {
            // SAFETY: `self.raw` is borrowed exclusively; NULL signals EOF drain to FFmpeg.
            check(unsafe { ffi::video_send(self.raw.as_ptr(), ptr::null()) })?;
        }
        Ok(())
    }
    pub fn receive(&mut self) -> Result<Option<i64>> {
        self.valid = false;
        self.out = Output::default();
        // SAFETY: `self.raw` is borrowed exclusively and `self.out` is a valid writable
        // `Output` struct.
        self.valid = check(unsafe { ffi::video_receive(self.raw.as_ptr(), &mut self.out) })? != 0;
        Ok(self.valid.then_some(self.out.pts))
    }
    pub fn audio(&mut self) -> Result<(i64, Vec<f32>)> {
        ensure!(self.valid && self.audio, "no audio frame");
        self.valid = false;
        // SAFETY: `self.raw` is borrowed exclusively, holds a freshly received audio
        // `AVFrame` (`self.valid && self.audio`), and `self.out` is writable.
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
        let (width, height) = if let Some((w, h)) = size {
            validate_size(w, h)?;
            o.width = w as c_int;
            o.height = h as c_int;
            (w, h)
        } else {
            let w = u32::try_from(o.width).context("invalid decoded frame width")?;
            let h = u32::try_from(o.height).context("invalid decoded frame height")?;
            validate_size(w, h)?;
            (w, h)
        };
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
        if let Some(device) = &self.device {
            let mut slot = self
                .pool
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop()
                .unwrap_or_else(|| Slot {
                    raw: ptr::null_mut(),
                    device: device.clone(),
                });
            // SAFETY: `self.raw` is an exclusively borrowed video decoder holding a valid
            // decoded frame (`self.valid && !self.audio`), `o` has validated dimensions
            // in `1..=16384`, and `slot.raw` is either NULL or a retired slot belonging
            // to `self.device` (whose `Arc<Device>` stays alive inside `slot`).
            let rendered = unsafe {
                ffi::video_render_gpu(self.raw.as_ptr(), o, &mut slot.raw, c_int::from(hdr), delay)
            };
            if rendered >= 0 && !slot.raw.is_null() {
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

pub fn validate_size(w: u32, h: u32) -> Result<()> {
    ensure!(
        (1..=16384).contains(&w) && (1..=16384).contains(&h),
        "output dimensions must be in 1..=16384"
    );
    Ok(())
}

// Compile-time thread-safety contract assertions.
// Negative `!Sync` assertions for `Source`, `Decoder`, `ThumbnailVideo`, and `Packet`
// are enforced via `compile_fail,E0277` doctests on each type.
const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<Device>();
    assert_send_sync::<GpuFrame>();
    assert_send_sync::<Frame>();
    assert_send_sync::<Interrupt>();
    assert_send::<Source>();
    assert_send::<Decoder>();
    assert_send::<ThumbnailVideo>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averror_invaliddata_matches_ffmpeg_runtime() {
        let mut buf = [0 as c_char; 128];
        // SAFETY: `buf` is a writable 128-byte buffer; forcing the trailing NUL
        // ensures `CStr::from_ptr` stays in-bounds.
        let (rc, msg) = unsafe {
            let rc = ffi::av_strerror(AVERROR_INVALIDDATA, buf.as_mut_ptr(), buf.len());
            buf[buf.len() - 1] = 0;
            let msg = CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned();
            (rc, msg)
        };
        assert_eq!(rc, 0, "FFmpeg should recognize AVERROR_INVALIDDATA");
        assert!(
            msg.to_ascii_lowercase().contains("invalid data"),
            "unexpected av_strerror output: {msg}"
        );
        let err = check(AVERROR_INVALIDDATA).unwrap_err();
        assert!(err.is::<InvalidData>());
    }

    #[test]
    fn check_handles_ok_and_generic_error() {
        assert_eq!(check(0).unwrap(), 0);
        assert_eq!(check(7).unwrap(), 7);
        let err = check(-1).unwrap_err();
        assert!(!err.is::<InvalidData>());
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn validate_size_enforces_bounds() {
        assert!(validate_size(0, 1).is_err());
        assert!(validate_size(1, 0).is_err());
        assert!(validate_size(1, 1).is_ok());
        assert!(validate_size(16384, 16384).is_ok());
        assert!(validate_size(16385, 16384).is_err());
        assert!(validate_size(16384, 16385).is_err());
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn device_new_rejects_null_inputs_before_ffi() {
        let dummy = 0u8;
        let features = (&raw const dummy).cast::<c_void>();
        // SAFETY: Pre-validation rejects zero handles, null features, and null
        // extension pointers before any FFI call is made.
        unsafe {
            assert!(Device::new(0, 1, &[], features, ()).is_err());
            assert!(Device::new(1, 0, &[], features, ()).is_err());
            assert!(Device::new(1, 1, &[], ptr::null(), ()).is_err());
            assert!(Device::new(1, 1, &[ptr::null()], features, ()).is_err());
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn device_platform_rejects_null_inputs_before_ffi() {
        // SAFETY: Pre-validation rejects null handles before any FFI call is made.
        unsafe {
            assert!(Device::platform(ptr::null_mut(), ptr::null_mut(), ()).is_err());
        }
    }

    #[test]
    fn interrupt_callback_handles_null_and_flag_updates() {
        // SAFETY: `source_is_aborted` explicitly accepts NULL.
        assert_eq!(unsafe { source_is_aborted(ptr::null()) }, 0);
        let flag = Arc::new(AtomicBool::new(false));
        let intr = Interrupt(Arc::downgrade(&flag));
        let ptr = Arc::as_ptr(&flag).cast::<c_void>();
        // SAFETY: `flag` stays alive across both callback invocations.
        assert_eq!(unsafe { source_is_aborted(ptr) }, 0);
        intr.set(true);
        // SAFETY: `flag` stays alive across both callback invocations.
        assert_eq!(unsafe { source_is_aborted(ptr) }, 1);
        intr.set(false);
        // SAFETY: `flag` stays alive across both callback invocations.
        assert_eq!(unsafe { source_is_aborted(ptr) }, 0);
        drop(flag);
        // After owner drop, `Interrupt::set` is a safe no-op.
        intr.set(true);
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
