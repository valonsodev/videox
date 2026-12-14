//! Typed opaque FFI declarations for FFmpeg and `media.c`.
//!
//! Uses zero-sized opaque types for C-owned and FFmpeg-allocated structs so
//! callers never depend on `sizeof(AVPacket)` or `bindgen`/`libclang`, while
//! still catching mismatched handle pointers at compile time.

#[cfg(not(any(windows, target_os = "macos")))]
use crate::vulkan::{RawVkPlan, RawVkProbe};
use std::ffi::{c_char, c_int, c_void};
use std::marker::{PhantomData, PhantomPinned};

macro_rules! opaque_type {
    ($($name:ident),+ $(,)?) => {
        $(
            #[repr(C)]
            pub(crate) struct $name {
                _data: [u8; 0],
                // Prevent auto-implementing `Send`, `Sync`, and `Unpin` on C-owned opaque types.
                _marker: PhantomData<(*mut u8, PhantomPinned)>,
            }
        )+
    };
}

opaque_type!(
    AvPacket,
    NativeDevice,
    NativeSlot,
    NativeSource,
    NativeDecoder,
);

/// Abort callback polled by FFmpeg's `AVIOInterruptCB` via `media.c`.
pub(crate) type VideoAbortCb = unsafe extern "C" fn(*const c_void) -> c_int;

/// Compile-time FFmpeg `FFERRTAG` (`-MKTAG(a, b, c, d)`).
const fn fferrtag(tag: &[u8; 4]) -> c_int {
    let bits = (tag[0] as u32)
        | ((tag[1] as u32) << 8)
        | ((tag[2] as u32) << 16)
        | ((tag[3] as u32) << 24);
    -(bits as c_int)
}

/// FFmpeg's `AVERROR_INVALIDDATA` (`FFERRTAG('I', 'N', 'D', 'A')`).
pub(crate) const AVERROR_INVALIDDATA: c_int = fferrtag(b"INDA");

/// FFmpeg's `AV_NOPTS_VALUE` (`INT64_MIN`).
pub(crate) const AV_NOPTS_VALUE: i64 = i64::MIN;

#[repr(C)]
#[derive(Default)]
pub(crate) struct RawInfo {
    pub id: c_int,
    pub kind: c_int,
    pub width: c_int,
    pub height: c_int,
    pub depth: c_int,
    pub primaries: c_int,
    pub transfer: c_int,
    pub matrix: c_int,
    pub range: c_int,
    pub sar_num: c_int,
    pub sar_den: c_int,
    pub rotation: c_int,
    pub start: i64,
    pub duration: i64,
    pub bitrate: i64,
    pub name: *const c_char,
    pub language: *const c_char,
    pub title: *const c_char,
    pub variant_bitrate: *const c_char,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct RawPacketMeta {
    pub stream: c_int,
    pub size: c_int,
    pub key: c_int,
    pub duration: i64,
    pub pts: i64,
    pub pos: i64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct Output {
    pub width: c_int,
    pub height: c_int,
    pub hardware: c_int,
    pub pts: i64,
    pub duration: i64,
    pub image: u64,
    pub sem: u64,
    pub value: u64,
    pub pass_ns: u64,
    pub mask_bytes: u64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub pixels: *const u8,
    pub samples: c_int,
    pub decoder: c_int,
    pub depth: c_int,
    pub primaries: c_int,
    pub transfer: c_int,
    pub matrix: c_int,
    pub range: c_int,
}

// SAFETY: Signatures match the C ABI of FFmpeg (`libavutil`/`libavcodec`) and
// the static C translation unit `src/media.c` compiled by `build.rs`.
unsafe extern "C" {
    // Direct FFmpeg C ABI (stable opaque-pointer API, FFmpeg 5.x–9.x+).
    pub(crate) fn av_strerror(code: c_int, msg: *mut c_char, len: usize) -> c_int;
    pub(crate) fn av_packet_alloc() -> *mut AvPacket;
    pub(crate) fn av_packet_free(pkt: *mut *mut AvPacket);
    pub(crate) fn av_packet_clone(src: *const AvPacket) -> *mut AvPacket;
    pub(crate) fn av_packet_unref(pkt: *mut AvPacket);

    // Native media/GPU/subtitle boundary in `media.c`.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_vulkan_probe(
        physical: u64,
        query_internal_sync: c_int,
        out: *mut RawVkProbe,
    ) -> c_int;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_device_create(
        instance: u64,
        physical: u64,
        extensions: *const *const c_char,
        count: c_int,
        features: *const c_void,
        plan: *const RawVkPlan,
        out: *mut u64,
    ) -> *mut NativeDevice;
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn video_platform_new(device: *mut c_void, queue: *mut c_void) -> *mut NativeDevice;
    #[cfg(all(test, not(any(windows, target_os = "macos"))))]
    pub(crate) fn video_vk_plan_valid(plan: *const RawVkPlan) -> c_int;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_device_wait_idle(d: *mut NativeDevice) -> c_int;
    pub(crate) fn video_device_free(d: *mut NativeDevice);
    pub(crate) fn video_slot_free(d: *mut NativeDevice, s: *mut NativeSlot);
    pub(crate) fn video_alloc(
        is_aborted: VideoAbortCb,
        abort_ctx: *const c_void,
    ) -> *mut NativeSource;
    pub(crate) fn video_open(
        s: *mut NativeSource,
        url: *const c_char,
        headers: *const c_char,
    ) -> c_int;
    pub(crate) fn video_close(s: *mut NativeSource);
    pub(crate) fn video_info(s: *mut NativeSource, i: c_int, out: *mut RawInfo) -> c_int;
    pub(crate) fn video_enable(s: *mut NativeSource, stream: c_int);
    pub(crate) fn video_select(s: *mut NativeSource, v: c_int, a: c_int, sub: c_int);
    pub(crate) fn video_reset_io(s: *mut NativeSource);
    pub(crate) fn video_seek(s: *mut NativeSource, us: i64) -> c_int;
    pub(crate) fn video_preroll(s: *mut NativeSource, d: *mut NativeDecoder, sub: c_int, us: i64);
    pub(crate) fn video_read_packet(
        s: *mut NativeSource,
        pkt: *mut AvPacket,
        meta: *mut RawPacketMeta,
    ) -> c_int;
    pub(crate) fn video_decoder(
        s: *mut NativeSource,
        stream: c_int,
        sub: c_int,
        device: *mut NativeDevice,
        rate: c_int,
        channels: c_int,
        sidecar: *mut NativeSource,
        thumbnail_threads: c_int,
        decode_backend: c_int,
    ) -> *mut NativeDecoder;
    pub(crate) fn video_swap_picture(d: *mut NativeDecoder);
    pub(crate) fn video_decoder_flush(d: *mut NativeDecoder, flush_subs: c_int);
    pub(crate) fn video_decoder_free(d: *mut NativeDecoder);
    pub(crate) fn video_send(d: *mut NativeDecoder, p: *const AvPacket) -> c_int;
    pub(crate) fn video_sub(d: *mut NativeDecoder, p: *const AvPacket);
    pub(crate) fn video_receive(d: *mut NativeDecoder, o: *mut Output) -> c_int;
    pub(crate) fn video_audio(d: *mut NativeDecoder, o: *mut Output) -> c_int;
    pub(crate) fn video_rgba_size(o: *const Output) -> c_int;
    pub(crate) fn video_render_rgba(
        d: *mut NativeDecoder,
        o: *mut Output,
        rgba: *mut u8,
        delay: i64,
    ) -> c_int;
    pub(crate) fn video_render_gpu(
        d: *mut NativeDecoder,
        o: *mut Output,
        slot: *mut *mut NativeSlot,
        hdr: c_int,
        delay: i64,
    ) -> c_int;
}
