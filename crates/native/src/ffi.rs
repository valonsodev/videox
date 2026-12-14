//! Typed opaque FFI declarations for FFmpeg and `media.c`.
//!
//! Uses zero-sized opaque types for C-owned and FFmpeg-allocated structs so
//! callers never depend on `sizeof(AVPacket)` or `bindgen`/`libclang`, while
//! still catching mismatched handle pointers at compile time.

use std::ffi::{c_char, c_int, c_void};

macro_rules! opaque_type {
    ($($name:ident),+ $(,)?) => {
        $(
            #[repr(C)]
            pub(crate) struct $name {
                _private: [u8; 0],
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

/// Compile-time FFmpeg `FFERRTAG` (`-MKTAG(a, b, c, d)`).
const fn fferrtag(tag: &[u8; 4]) -> i32 {
    let bits = (tag[0] as u32)
        | ((tag[1] as u32) << 8)
        | ((tag[2] as u32) << 16)
        | ((tag[3] as u32) << 24);
    -(bits as i32)
}

/// FFmpeg's `AVERROR_INVALIDDATA` (`FFERRTAG('I', 'N', 'D', 'A')`).
pub(crate) const AVERROR_INVALIDDATA: i32 = fferrtag(b"INDA");

/// FFmpeg's `AV_NOPTS_VALUE` (`INT64_MIN`).
pub(crate) const AV_NOPTS_VALUE: i64 = i64::MIN;

#[repr(C)]
#[derive(Default)]
pub(crate) struct RawInfo {
    pub id: i32,
    pub kind: i32,
    pub width: i32,
    pub height: i32,
    pub depth: i32,
    pub primaries: i32,
    pub transfer: i32,
    pub matrix: i32,
    pub range: i32,
    pub sar_num: i32,
    pub sar_den: i32,
    pub rotation: i32,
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
    pub stream: i32,
    pub size: i32,
    pub key: i32,
    pub duration: i64,
    pub pts: i64,
    pub pos: i64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct Output {
    pub width: i32,
    pub height: i32,
    pub hardware: i32,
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
    pub samples: i32,
    pub decoder: i32,
    pub depth: i32,
    pub primaries: i32,
    pub transfer: i32,
    pub matrix: i32,
    pub range: i32,
}

unsafe extern "C" {
    // Direct FFmpeg C ABI (stable opaque-pointer API, FFmpeg 5.x–9.x+).
    pub(crate) fn av_strerror(code: c_int, msg: *mut c_char, len: usize) -> c_int;
    pub(crate) fn av_packet_alloc() -> *mut AvPacket;
    pub(crate) fn av_packet_free(pkt: *mut *mut AvPacket);
    pub(crate) fn av_packet_clone(src: *const AvPacket) -> *mut AvPacket;
    pub(crate) fn av_packet_unref(pkt: *mut AvPacket);

    // Native media/GPU/subtitle boundary in `media.c`.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_device_new(
        instance: u64,
        physical: u64,
        extensions: *const *const c_char,
        count: i32,
        features: *const c_void,
        out: *mut u64,
        family: *mut u32,
    ) -> *mut NativeDevice;
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn video_platform_new(device: *mut c_void, queue: *mut c_void) -> *mut NativeDevice;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_device_wait_idle(d: *mut NativeDevice) -> i32;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_host_queue(d: *mut NativeDevice) -> u32;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_internal_sync(d: *mut NativeDevice) -> i32;
    pub(crate) fn video_device_free(d: *mut NativeDevice);
    pub(crate) fn video_slot_free(d: *mut NativeDevice, s: *mut NativeSlot);
    pub(crate) fn video_alloc() -> *mut NativeSource;
    pub(crate) fn video_abort(s: *mut NativeSource, flag: i32);
    pub(crate) fn video_open(
        s: *mut NativeSource,
        url: *const c_char,
        headers: *const c_char,
    ) -> i32;
    pub(crate) fn video_close(s: *mut NativeSource);
    pub(crate) fn video_info(s: *mut NativeSource, i: i32, out: *mut RawInfo) -> i32;
    pub(crate) fn video_enable(s: *mut NativeSource, stream: i32);
    pub(crate) fn video_select(s: *mut NativeSource, v: i32, a: i32, sub: i32);
    pub(crate) fn video_reset_io(s: *mut NativeSource);
    pub(crate) fn video_seek(s: *mut NativeSource, us: i64) -> i32;
    pub(crate) fn video_preroll(s: *mut NativeSource, d: *mut NativeDecoder, sub: i32, us: i64);
    pub(crate) fn video_read_packet(
        s: *mut NativeSource,
        pkt: *mut AvPacket,
        meta: *mut RawPacketMeta,
    ) -> i32;
    pub(crate) fn video_decoder(
        s: *mut NativeSource,
        stream: i32,
        sub: i32,
        device: *mut NativeDevice,
        rate: i32,
        channels: i32,
        sidecar: *mut NativeSource,
        thumbnail_threads: i32,
    ) -> *mut NativeDecoder;
    pub(crate) fn video_swap_picture(d: *mut NativeDecoder);
    pub(crate) fn video_decoder_flush(d: *mut NativeDecoder, flush_subs: i32);
    pub(crate) fn video_decoder_free(d: *mut NativeDecoder);
    pub(crate) fn video_send(d: *mut NativeDecoder, p: *mut AvPacket) -> i32;
    pub(crate) fn video_sub(d: *mut NativeDecoder, p: *mut AvPacket);
    pub(crate) fn video_receive(d: *mut NativeDecoder, o: *mut Output) -> i32;
    pub(crate) fn video_audio(d: *mut NativeDecoder, o: *mut Output) -> i32;
    pub(crate) fn video_rgba_size(o: *const Output) -> i32;
    pub(crate) fn video_render_rgba(
        d: *mut NativeDecoder,
        o: *mut Output,
        rgba: *mut u8,
        delay: i64,
    ) -> i32;
    pub(crate) fn video_render_gpu(
        d: *mut NativeDecoder,
        o: *mut Output,
        slot: *mut *mut NativeSlot,
        hdr: i32,
        delay: i64,
    ) -> i32;
}
