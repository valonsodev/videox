//! Typed opaque FFI declarations for FFmpeg and `media.c`.
//!
//! Uses zero-sized opaque types for C-owned and FFmpeg-allocated structs so
//! callers never depend on `sizeof(AVPacket)` or `bindgen`/`libclang`, while
//! still catching mismatched handle pointers at compile time.

#[cfg(not(any(windows, target_os = "macos")))]
use crate::vulkan::RawVkPlan;
#[cfg(not(any(windows, target_os = "macos")))]
use ash::vk;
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

opaque_type!(AvPacket, NativeDevice, NativeSource, NativeDecoder,);

#[cfg(not(any(windows, target_os = "macos")))]
opaque_type!(NativeSlot);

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
    pub sample_rate: c_int,
    pub channels: c_int,
    pub subtitle_format: c_int,
    pub is_default: c_int,
    pub is_forced: c_int,
    pub rotation: f64,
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
    pub(crate) fn video_ffmpeg_queue_locks() -> c_int;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_device_import(
        instance: vk::Instance,
        physical: vk::PhysicalDevice,
        device: vk::Device,
        extensions: *const *const c_char,
        count: c_int,
        features: *const vk::PhysicalDeviceFeatures2<'_>,
        plan: *const RawVkPlan,
        drm: *const vk::PhysicalDeviceDrmPropertiesEXT<'_>,
        get_proc_addr: vk::PFN_vkGetInstanceProcAddr,
    ) -> *mut NativeDevice;
    #[cfg(windows)]
    pub(crate) fn video_d3d_import(device: *mut c_void) -> *mut NativeDevice;
    #[cfg(windows)]
    pub(crate) fn video_d3d_lock(device: *mut NativeDevice, on: bool);
    #[cfg(windows)]
    pub(crate) fn video_d3d_render(
        d: *mut NativeDecoder,
        o: *mut Output,
        shared: *mut c_void,
        hdr: c_int,
        now: i64,
    ) -> c_int;
    #[cfg(target_os = "macos")]
    pub(crate) fn video_metal_import() -> *mut NativeDevice;
    #[cfg(target_os = "macos")]
    pub(crate) fn video_pixel_buffer(d: *mut NativeDecoder, rotation: *mut c_int) -> *const c_void;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_vk_plan_valid(plan: *const RawVkPlan) -> c_int;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_lock_queues(d: *mut NativeDevice);
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_unlock_queues(d: *mut NativeDevice);
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_slot_ready(slot: *const NativeSlot, semaphore: *mut u64) -> u64;
    pub(crate) fn video_device_free(d: *mut NativeDevice);
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_slot_free(d: *mut NativeDevice, s: *mut NativeSlot);
    pub(crate) fn video_alloc(
        is_aborted: VideoAbortCb,
        abort_ctx: *const c_void,
    ) -> *mut NativeSource;
    pub(crate) fn video_open(
        s: *mut NativeSource,
        url: *const c_char,
        headers: *const c_char,
        origin: *mut i64,
    ) -> c_int;
    pub(crate) fn video_close(s: *mut NativeSource);
    pub(crate) fn video_info(s: *mut NativeSource, i: c_int, out: *mut RawInfo) -> c_int;
    pub(crate) fn video_enable(s: *mut NativeSource, stream: c_int);
    pub(crate) fn video_select(s: *mut NativeSource, v: c_int, a: c_int, sub: c_int);
    pub(crate) fn video_reset_io(s: *mut NativeSource);
    pub(crate) fn video_seek(s: *mut NativeSource, us: i64) -> c_int;
    pub(crate) fn video_preroll(
        s: *mut NativeSource,
        d: *mut NativeDecoder,
        video: c_int,
        sub: c_int,
        start: i64,
        stop: i64,
        ops: *const SubtitleOps,
    );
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
        config: *const DecodeConfig,
        hw_failed: *mut c_int,
    ) -> *mut NativeDecoder;
    pub(crate) fn video_swap_picture(d: *mut NativeDecoder);
    pub(crate) fn video_stash_picture(d: *mut NativeDecoder);
    pub(crate) fn video_exchange_picture(d: *mut NativeDecoder);
    pub(crate) fn video_decoder_flush(d: *mut NativeDecoder, flush_subs: c_int);
    pub(crate) fn video_decoder_free(d: *mut NativeDecoder);
    pub(crate) fn video_send(d: *mut NativeDecoder, p: *const AvPacket) -> c_int;
    pub(crate) fn video_sub(d: *mut NativeDecoder, p: *const AvPacket, ops: *const SubtitleOps);
    pub(crate) fn video_sub_style(d: *mut NativeDecoder, style: *const SubStyle) -> c_int;
    pub(crate) fn video_sub_bounds(d: *mut NativeDecoder, out: *mut f64) -> c_int;
    pub(crate) fn video_receive(d: *mut NativeDecoder, o: *mut Output) -> c_int;
    pub(crate) fn video_audio_size(d: *mut NativeDecoder, delay: *mut i64) -> c_int;
    pub(crate) fn video_audio(d: *mut NativeDecoder, samples: *mut f32, capacity: c_int) -> c_int;
    pub(crate) fn video_rgba_size(o: *const Output) -> c_int;
    pub(crate) fn video_render_rgba(d: *mut NativeDecoder, o: *mut Output, rgba: *mut u8) -> c_int;
    pub(crate) fn video_layers(
        d: *mut NativeDecoder,
        o: *mut Output,
        now: i64,
        cursor: *mut LayerCursor,
    );
    pub(crate) fn video_next_layer(cursor: *mut LayerCursor, layer: *mut Layer) -> c_int;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) fn video_render_gpu(
        d: *mut NativeDecoder,
        o: *mut Output,
        slot: *mut *mut NativeSlot,
        hdr: c_int,
        now: i64,
    ) -> c_int;
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct LayerCursor {
    mask: *mut c_void,
    bitmap: *mut c_void,
    remaining: c_int,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct Layer {
    pub data: *const u8,
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
    pub stride: c_int,
    pub color: u32,
    pub rgba: c_int,
}

#[repr(C)]
pub(crate) struct DecodeConfig {
    pub backend: i32,
    pub ordinal: i32,
    pub rotation: i32,
    pub threads: i32,
    pub thumbnail: i32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct SubStyle {
    pub scale: f64,
    pub text: u32,
    pub outline: u32,
    pub back: u32,
    pub edge: c_int,
    pub v_anchor: c_int,
    pub v_margin: f64,
    pub font: *const c_char,
    pub enabled: c_int,
    pub edge_width: f64,
    pub bold: c_int,
    pub align: c_int,
    pub center: f64,
}

#[repr(C)]
pub(crate) struct SubtitleOps {
    pub origin: i64,
    pub next: i64,
    pub timestamp: extern "C" fn(i64, i64, i64, i64) -> i64,
    pub palette: unsafe extern "C" fn(*mut u8, *const u8, usize, *const u8, usize),
}
