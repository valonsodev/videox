//! An owned FFmpeg packet. Clones share the reference-counted compressed payload.

use crate::ffi::{self, AV_NOPTS_VALUE, RawPacketMeta};
use anyhow::{Result, bail};
use std::ptr::NonNull;

/// RAII owner of a heap-allocated FFmpeg `AVPacket`.
pub(crate) struct AvPacket(NonNull<ffi::AvPacket>);

impl AvPacket {
    /// Allocates an empty FFmpeg packet via `av_packet_alloc()`.
    pub(crate) fn alloc() -> Result<Self> {
        // SAFETY: `av_packet_alloc` has no preconditions and returns either a
        // freshly allocated `AVPacket` owned by the caller or NULL on OOM.
        let Some(ptr) = NonNull::new(unsafe { ffi::av_packet_alloc() }) else {
            bail!("packet allocation failed");
        };
        Ok(Self(ptr))
    }

    /// Creates an independently owned header sharing the reference-counted
    /// compressed payload buffer (`av_packet_clone`), without copying data.
    pub(crate) fn try_clone(&self) -> Option<Self> {
        // SAFETY: `self.0` points to a valid live `AVPacket` and `AvPacket` is `!Sync`,
        // so no other thread concurrently mutates its header while `av_packet_clone`
        // allocates a new header and atomically increments `AVBufferRef` refcounts.
        NonNull::new(unsafe { ffi::av_packet_clone(self.0.as_ptr()) }).map(Self)
    }

    /// Releases any payload/side-data references while keeping the header
    /// allocation for reuse across reads.
    pub(crate) fn unref(&mut self) {
        // SAFETY: `self.0` is exclusively owned and valid.
        unsafe { ffi::av_packet_unref(self.0.as_ptr()) };
    }

    pub(crate) fn as_ptr(&self) -> *const ffi::AvPacket {
        self.0.as_ptr()
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut ffi::AvPacket {
        self.0.as_ptr()
    }
}

// SAFETY: Each `AvPacket` has a single Rust owner (`!Sync`). Shared compressed
// payloads inside FFmpeg use atomic `AVBufferRef` reference counts, so moving a
// packet (or clones of it) across threads is thread-safe.
unsafe impl Send for AvPacket {}

impl Drop for AvPacket {
    fn drop(&mut self) {
        let mut ptr = self.0.as_ptr();
        // SAFETY: `ptr` was allocated by `av_packet_alloc` or `av_packet_clone`
        // and is uniquely owned by `self`.
        unsafe { ffi::av_packet_free(&mut ptr) };
    }
}

/// Demuxer-assigned identity of a packet: the opening [`Source`](crate::Source)
/// and the stream index FFmpeg reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    pub(crate) source: u64,
    pub(crate) stream: u32,
}

/// Demuxed compressed packet with source-relative presentation metadata.
///
/// The stream index belongs to the demuxer. A caller cannot relabel a packet.
///
/// ```compile_fail,E0615
/// fn relabel(packet: &mut videox_native::Packet) {
///     packet.stream = 2;
/// }
/// ```
///
/// `Packet` is `Send` (packets can move to a decoder thread) and `!Sync`.
///
/// ```compile_fail,E0277
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<videox_native::Packet>();
/// ```
pub struct Packet {
    raw: AvPacket,
    pos: i64,
    origin: Origin,
    /// Compressed payload size in bytes.
    pub size: usize,
    /// Packet duration in microseconds, when known.
    pub duration: i64,
    /// Whether this packet is marked as a keyframe.
    pub key: bool,
    /// Stream presentation time relative to the source origin, in microseconds.
    pub pts: Option<i64>,
}

impl Packet {
    pub(crate) fn from_raw(raw: AvPacket, meta: RawPacketMeta, source: u64) -> Self {
        Self {
            raw,
            pos: meta.pos,
            origin: Origin {
                source,
                stream: meta.stream.unsigned_abs(),
            },
            size: usize::try_from(meta.size).unwrap_or(0),
            duration: meta.duration,
            key: meta.key != 0,
            pts: (meta.pts != AV_NOPTS_VALUE).then_some(meta.pts),
        }
    }

    pub(crate) fn as_ptr(&self) -> *const ffi::AvPacket {
        self.raw.as_ptr()
    }

    pub(crate) fn origin(&self) -> Origin {
        self.origin
    }

    /// Index of the stream this packet came from.
    #[must_use]
    pub fn stream(&self) -> u32 {
        self.origin.stream
    }

    /// Byte offset in the input, when reported by the demuxer.
    pub fn position(&self) -> Option<u64> {
        u64::try_from(self.pos).ok()
    }

    /// Retain the compressed packet payload without borrowing the demuxer.
    pub fn try_clone(&self) -> Option<Self> {
        let raw = self.raw.try_clone()?;
        Some(Self {
            raw,
            pos: self.pos,
            origin: self.origin,
            size: self.size,
            duration: self.duration,
            key: self.key,
            pts: self.pts,
        })
    }
}

// Compile-time assertions: `Packet` is `Send` (derived automatically from `AvPacket`)
// and `Option<Packet>` benefits from `NonNull` niche optimization.
const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<Packet>();
    assert!(std::mem::size_of::<Option<Packet>>() == std::mem::size_of::<Packet>());
};
