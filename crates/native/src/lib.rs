//! Ownership boundary for FFmpeg, `libass`, `libplacebo`, and native GPU interop.
//!
//! Raw FFI declarations remain crate-private.
//!
//! ```compile_fail,E0603
//! let _ = wgpu_video_native::ffi::av_packet_alloc;
//! ```

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

mod decoder;
mod ffi;
mod metadata;
mod packet;
mod platform;
mod vulkan;

pub use decoder::{AudioDecoder, Frame, GpuFrame, Pixels, ThumbnailVideo, VideoDecoder};
pub use metadata::{DecoderKind, Kind, MediaInfo, SourceColor, Track};
pub use packet::Packet;
pub use platform::validate_size;

use anyhow::{Context, Result, bail, ensure};
use ffi::{AVERROR_INVALIDDATA, NativeDevice, NativeSource};
use packet::AvPacket;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr::{self, NonNull},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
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

/// Shared native GPU device backing hardware video decoding and rendering.
///
/// `Device` keeps its host graphics owner alive until native teardown completes.
pub struct Device {
    raw: NonNull<NativeDevice>,
    handle: u64,
    family: u32,
    #[cfg(not(any(windows, target_os = "macos")))]
    host_queue: u32,
    #[cfg(not(any(windows, target_os = "macos")))]
    internally_synchronized: bool,
    #[cfg(not(any(windows, target_os = "macos")))]
    vendor_id: u32,
    #[cfg(not(any(windows, target_os = "macos")))]
    video_decode_caps: vulkan::VulkanVideoDecodeCaps,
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
    /// Create a Vulkan video device from host handles and enabled extensions.
    ///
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
        let count = c_int::try_from(extensions.len()).context("too many Vulkan extensions")?;
        // SAFETY: Caller guarantees every non-null extension pointer is a valid
        // static NUL-terminated C string; `parse_extensions` rejects null entries.
        let ext_caps = unsafe { vulkan::parse_extensions(extensions) }?;
        let mut probe = vulkan::RawVkProbe::default();
        // SAFETY: `physical` is a valid non-null `VkPhysicalDevice` per caller
        // contract and `probe` is an exclusively owned writable `RawVkProbe`.
        let probed = unsafe {
            ffi::video_vulkan_probe(
                physical,
                c_int::from(ext_caps.has_internal_sync),
                &mut probe,
            )
        };
        ensure!(
            probed == 0,
            "failed to probe Vulkan physical device capabilities"
        );
        let plan = vulkan::plan_vulkan_device(&probe, ext_caps, vulkan::QueueMode::from_env())
            .context("no compatible Vulkan video device or safely synchronized graphics queue")?;
        let mut handle = 0u64;
        // SAFETY: Non-null handles, feature chain, and extension pointers are verified
        // above; caller upholds Vulkan handle validity, `'static` extension strings,
        // `VkPhysicalDeviceFeatures2` layout, and `owner` lifetime. `plan.raw` was
        // constructed and bounds-checked by `plan_vulkan_device`.
        let raw = NonNull::new(unsafe {
            ffi::video_device_create(
                instance,
                physical,
                extensions.as_ptr(),
                count,
                features,
                &plan.raw,
                &mut handle,
            )
        })
        .context("no compatible Vulkan video device or safely synchronized graphics queue")?;
        ensure!(handle != 0, "native Vulkan device returned null handle");
        Ok(Arc::new(Self {
            raw,
            handle,
            family: plan.graphics_family(),
            host_queue: plan.host_queue(),
            internally_synchronized: plan.internally_synchronized(),
            vendor_id: plan.vendor_id,
            video_decode_caps: plan.video_decode_caps,
            _owner: Box::new(owner),
        }))
    }
    /// Attach native video rendering to an existing Windows DX12 or macOS Metal device.
    ///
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
    /// Lock native media queues and call `vkDeviceWaitIdle`.
    ///
    /// # Safety
    /// The caller must hold exclusive access to the host Vulkan queue, matching
    /// `vkDeviceWaitIdle` external synchronization rules for the host queue.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub unsafe fn wait_idle(&self) -> i32 {
        // SAFETY: `self.raw` is a live `NativeDevice`. Caller guarantees exclusive
        // host-queue access; `video_device_wait_idle` locks the native media queues
        // before invoking `vkDeviceWaitIdle`.
        unsafe { ffi::video_device_wait_idle(self.raw.as_ptr()) }
    }
    /// Raw native device handle (`VkDevice`, `ID3D12Device*`, or `id<MTLDevice>`).
    pub fn handle(&self) -> u64 {
        self.handle
    }
    /// Queue index reserved for the host on the chosen Vulkan graphics family.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn host_queue(&self) -> u32 {
        self.host_queue
    }
    /// Whether the Vulkan device uses `VK_KHR_internally_synchronized_queues`.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn internally_synchronized(&self) -> bool {
        self.internally_synchronized
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn select_decode_backend(&self, codec_name: &str) -> c_int {
        vulkan::select_decoder_backend_from_env(self.vendor_id, self.video_decode_caps, codec_name)
            .as_native()
    }
    /// Chosen Vulkan graphics queue family index, or `0` on Windows and macOS.
    pub fn family(&self) -> u32 {
        self.family
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `video_device_create` or `video_platform_new`
        // and is uniquely owned here. `Drop::drop` runs before fields drop, so
        // `self._owner` keeps the host graphics instance/device alive until after
        // `video_device_free` returns.
        unsafe { ffi::video_device_free(self.raw.as_ptr()) }
    }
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
    /// Set or clear the FFmpeg I/O interrupt flag. A dropped source turns this into a no-op.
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
        // Distinguishes packets and decoders of different sources; never reused.
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        Source {
            raw,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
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
/// `Source` is `Send` (it can move to a demux worker) and `!Sync` because FFmpeg's
/// `AVFormatContext` cannot be shared across threads. Use [`Interrupt`] for
/// cross-thread cancellation.
///
/// ```compile_fail,E0277
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<wgpu_video_native::Source>();
/// ```
pub struct Source {
    raw: NonNull<NativeSource>,
    // Unique per opened source; tags packets so decoders reject foreign input.
    id: u64,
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
    /// Open and probe `url` with default FFmpeg options.
    pub fn open(url: &str) -> Result<Self> {
        Self::open_with_headers(url, None)
    }
    /// Open `url`. For HTTP(S) sources, `headers` holds extra request header
    /// lines, each terminated by CRLF.
    pub fn open_with_headers(url: &str, headers: Option<&str>) -> Result<Self> {
        Self::open_interruptible(url, headers, |_| {})
    }
    /// Register an [`Interrupt`] before opening or probing a potentially slow source.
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
    /// Create a cross-thread cancellation handle for this source.
    pub fn interrupt(&self) -> Interrupt {
        Interrupt(Arc::downgrade(&self.abort))
    }
    pub(crate) fn query_info(&self, index: c_int, out: &mut ffi::RawInfo) -> bool {
        // SAFETY: Every `Source` is successfully opened (`fmt != NULL`) and `!Sync`, so
        // no concurrent thread accesses `AVFormatContext` during `video_info`. `out` is
        // a valid writable `RawInfo`.
        unsafe { ffi::video_info(self.raw.as_ptr(), index, out) != 0 }
    }
    /// Query container metadata, tracks, and chapters from the opened demuxer.
    pub fn info(&self) -> MediaInfo {
        metadata::build_media_info(self)
    }
    /// Enable a second live variant until its first random-access packet.
    pub fn enable(&mut self, stream: i32) {
        // SAFETY: `self.raw` is a live opened `NativeSource` borrowed exclusively.
        unsafe { ffi::video_enable(self.raw.as_ptr(), stream) }
    }
    /// Mark active video, audio, and subtitle stream indices (`-1` disables a stream).
    pub fn select(&mut self, v: i32, a: i32, s: i32) {
        // SAFETY: `self.raw` is a live opened `NativeSource` borrowed exclusively.
        unsafe { ffi::video_select(self.raw.as_ptr(), v, a, s) }
    }
    /// Clear EOF and error flags on the underlying FFmpeg I/O context.
    pub fn reset_io(&mut self) {
        // SAFETY: `self.raw` is a live opened `NativeSource` borrowed exclusively.
        unsafe { ffi::video_reset_io(self.raw.as_ptr()) }
    }
    /// Seek to `us` microseconds relative to stream start.
    pub fn seek(&mut self, us: i64) -> Result<()> {
        // SAFETY: `self.raw` is a live opened `NativeSource` borrowed exclusively.
        check(unsafe { ffi::video_seek(self.raw.as_ptr(), us) })?;
        Ok(())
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
    /// Read the next compressed packet, or `None` at end of input.
    pub fn read(&mut self) -> Result<Option<Packet>> {
        let mut raw = AvPacket::alloc()?;
        let Some(meta) = self.read_into(&mut raw)? else {
            return Ok(None);
        };
        Ok(Some(Packet::from_raw(raw, meta, self.id)))
    }
}

// Compile-time thread-safety contract assertions.
// Negative `!Sync` assertions for `Source`, `VideoDecoder`, `AudioDecoder`,
// `ThumbnailVideo`, and `Packet`
// are enforced via `compile_fail,E0277` doctests on each type.
const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<Device>();
    assert_send_sync::<GpuFrame>();
    assert_send_sync::<Frame>();
    assert_send_sync::<Interrupt>();
    assert_send::<Source>();
    assert_send::<VideoDecoder>();
    assert_send::<AudioDecoder>();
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

    #[test]
    fn video_rgba_size_matches_packed_rgba_and_rejects_invalid_dimensions() {
        for (w, h) in [(1, 1), (13, 7), (1920, 1080), (3840, 2160), (7680, 4320)] {
            let o = ffi::Output {
                width: w,
                height: h,
                ..ffi::Output::default()
            };
            // SAFETY: `o` is a valid `Output` struct with positive dimensions.
            let native_len = check(unsafe { ffi::video_rgba_size(&o) }).unwrap() as usize;
            assert_eq!(native_len, (w as usize) * (h as usize) * 4);
        }
        for (w, h) in [(0, 1080), (-1, 1080), (1920, 0), (1920, -4)] {
            let o = ffi::Output {
                width: w,
                height: h,
                ..ffi::Output::default()
            };
            // SAFETY: `o` is a valid `Output` struct; FFmpeg rejects non-positive dimensions.
            assert!(check(unsafe { ffi::video_rgba_size(&o) }).is_err());
        }
    }
}
