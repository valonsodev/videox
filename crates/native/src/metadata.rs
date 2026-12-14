//! Safe Rust media, track, chapter, and color metadata extraction.
//!
//! All C strings from untrusted media containers are decoded with lossy UTF-8
//! conversion (`CStr::to_string_lossy`) instead of `str::from_utf8_unchecked`,
//! and numeric metadata such as HLS `variant_bitrate` is parsed in Rust.

use crate::Source;
use crate::ffi::RawInfo;
use std::ffi::{CStr, c_char, c_int};

/// Hardware or software decoder backend reported on a rendered frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderKind {
    /// CPU software decoder.
    Software,
    /// Vulkan Video hardware decoder.
    VulkanVideo,
    /// NVIDIA NVDEC hardware decoder.
    Nvdec,
    /// Linux VA-API hardware decoder.
    Vaapi,
    /// Windows Direct3D 11 Video Acceleration decoder.
    D3d11va,
    /// macOS VideoToolbox hardware decoder.
    VideoToolbox,
}

impl DecoderKind {
    pub(crate) fn from_native(code: c_int) -> Self {
        match code {
            1 => Self::VulkanVideo,
            2 => Self::Nvdec,
            3 => Self::Vaapi,
            4 => Self::D3d11va,
            5 => Self::VideoToolbox,
            _ => Self::Software,
        }
    }
}

/// Original bit depth and FFmpeg color identifiers before conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceColor {
    /// Component bit depth reported by the decoder.
    pub depth: i32,
    /// FFmpeg `AVColorPrimaries` value.
    pub primaries: i32,
    /// FFmpeg `AVColorTransferCharacteristic` value.
    pub transfer: i32,
    /// FFmpeg `AVColorSpace` matrix value.
    pub matrix: i32,
    /// FFmpeg `AVColorRange` value.
    pub range: i32,
}

/// Kind of stream or entry reported in [`MediaInfo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Video stream.
    Video,
    /// Audio stream.
    Audio,
    /// Subtitle stream.
    Subtitle,
    /// Embedded attachment such as a font.
    Attachment,
    /// Chapter marker entry.
    Chapter,
    /// Any other container stream kind.
    Other,
}

impl Kind {
    pub(crate) fn from_native(kind: c_int) -> Self {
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

/// Metadata for one stream or chapter reported by FFmpeg.
#[derive(Debug, Clone)]
pub struct Track {
    /// Container stream index or chapter index.
    pub id: i32,
    /// Entry kind.
    pub kind: Kind,
    /// Coded width in pixels (`0` for non-video tracks).
    pub width: u32,
    /// Coded height in pixels (`0` for non-video tracks).
    pub height: u32,
    /// Sample aspect ratio numerator.
    pub sar_num: i32,
    /// Sample aspect ratio denominator.
    pub sar_den: i32,
    /// Clockwise display rotation in degrees (`0`, `90`, `180`, or `270`).
    pub rotation: i32,
    /// Source component bit depth.
    pub depth: i32,
    /// FFmpeg `AVColorPrimaries` value.
    pub primaries: i32,
    /// FFmpeg `AVColorTransferCharacteristic` value.
    pub transfer: i32,
    /// FFmpeg `AVColorSpace` matrix value.
    pub matrix: i32,
    /// FFmpeg `AVColorRange` value.
    pub range: i32,
    /// Start timestamp in microseconds (used for chapters).
    pub start: i64,
    /// Duration in microseconds, when known.
    pub duration: i64,
    /// Bitrate in bits per second, including parsed HLS `variant_bitrate` tags.
    pub bitrate: i64,
    /// FFmpeg codec name.
    pub codec: String,
    /// Language tag from stream metadata.
    pub language: String,
    /// Title tag from stream or chapter metadata.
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

/// Container metadata, streams, and chapters probed from a [`Source`].
#[derive(Debug, Clone)]
pub struct MediaInfo {
    /// Container title metadata, if present.
    pub title: String,
    /// FFmpeg demuxer format name.
    pub format: String,
    /// Container duration in microseconds, when known.
    pub duration: Option<i64>,
    /// Whether the input supports random-access seeking.
    pub seekable: bool,
    /// Streams in container order.
    pub tracks: Vec<Track>,
    /// Chapter entries in container order.
    pub chapters: Vec<Track>,
}

impl MediaInfo {
    /// Stream index of the first track matching `kind`.
    pub fn first(&self, kind: Kind) -> Option<i32> {
        self.tracks.iter().find(|t| t.kind == kind).map(|t| t.id)
    }
}

/// Converts a nullable C string to an owned UTF-8 `String` without UB on
/// invalid UTF-8 bytes from untrusted media containers.
///
/// # Safety
/// If `ptr` is non-null, it must point to a valid NUL-terminated C string whose
/// memory remains readable and unmutated for the duration of this call.
pub(crate) unsafe fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: Caller guarantees `ptr` points to a valid, live NUL-terminated C string.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Parses an HLS `variant_bitrate` tag value in base 10, matching `strtoll(..., 10)`
/// semantics for valid integers while clamping overflow and returning `0` on empty
/// or malformed values.
pub(crate) fn parse_variant_bitrate(raw: &str) -> i64 {
    let trimmed = raw.trim_start();
    let (neg, rest) = if let Some(s) = trimmed.strip_prefix('-') {
        (true, s)
    } else if let Some(s) = trimmed.strip_prefix('+') {
        (false, s)
    } else {
        (false, trimmed)
    };
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return 0;
    }
    let digits = &rest[..digits_len];
    let mut acc: i64 = 0;
    for b in digits.bytes() {
        let d = (b - b'0') as i64;
        acc = if neg {
            acc.saturating_mul(10).saturating_sub(d)
        } else {
            acc.saturating_mul(10).saturating_add(d)
        };
    }
    acc
}

pub(crate) fn build_media_info(source: &Source) -> MediaInfo {
    let mut raw = RawInfo::default();
    let has_container = source.query_info(-1, &mut raw);
    let (title, format) = if has_container {
        // SAFETY: `query_info` returned `true`, so `video_info` populated `raw.title`
        // and `raw.name` with either NULL or NUL-terminated strings borrowed from
        // `source`'s `AVFormatContext` (which is `!Sync` and kept alive by `&Source`).
        unsafe { (cstr_lossy(raw.title), cstr_lossy(raw.name)) }
    } else {
        (String::new(), String::new())
    };
    // HLS VOD seeks by segment even when HTTP cannot seek the playlist.
    let seekable = has_container
        && if format == "hls" {
            raw.duration > 0
        } else {
            raw.id != 0
        };
    let mut info = MediaInfo {
        title,
        format,
        duration: (has_container && raw.duration > 0).then_some(raw.duration),
        seekable,
        tracks: vec![],
        chapters: vec![],
    };
    for id in 0..=c_int::MAX {
        if !source.query_info(id, &mut raw) {
            break;
        }
        let kind = Kind::from_native(raw.kind);
        let bitrate = if raw.variant_bitrate.is_null() {
            raw.bitrate
        } else {
            // SAFETY: `video_info` returned `1`, so `raw.variant_bitrate` points to
            // a NUL-terminated string owned by `source`'s live `AVFormatContext`.
            let tag = unsafe { cstr_lossy(raw.variant_bitrate) };
            parse_variant_bitrate(&tag)
        };
        // SAFETY: `video_info` returned `1`, so `raw.name`, `raw.language`, and
        // `raw.title` are either NULL or valid NUL-terminated C strings owned by
        // `source`'s live, unmutated `AVFormatContext`.
        let (codec, language, title) = unsafe {
            (
                cstr_lossy(raw.name),
                cstr_lossy(raw.language),
                cstr_lossy(raw.title),
            )
        };
        let (sar_num, sar_den) = if raw.sar_num > 0 && raw.sar_den > 0 {
            (raw.sar_num, raw.sar_den)
        } else {
            (1, 1)
        };
        let track = Track {
            id: raw.id,
            kind,
            width: u32::try_from(raw.width).unwrap_or(0),
            height: u32::try_from(raw.height).unwrap_or(0),
            sar_num,
            sar_den,
            rotation: quarter_turns(raw.rotation) * 90,
            depth: raw.depth,
            primaries: raw.primaries,
            transfer: raw.transfer,
            matrix: raw.matrix,
            range: raw.range,
            start: if kind == Kind::Chapter {
                raw.start.saturating_sub(source.origin)
            } else {
                raw.start
            },
            duration: raw.duration,
            bitrate,
            codec,
            language,
            title,
        };
        if kind == Kind::Chapter {
            info.chapters.push(track);
        } else {
            info.tracks.push(track);
        }
    }
    info
}

fn track_info(source: &Source, id: i32, kind: Kind) -> Option<RawInfo> {
    let mut raw = RawInfo::default();
    (id >= 0 && source.query_info(id, &mut raw) && Kind::from_native(raw.kind) == kind)
        .then_some(raw)
}

pub(crate) fn has_track(source: &Source, id: i32, kind: Kind) -> bool {
    track_info(source, id, kind).is_some()
}

fn quarter_turns(degrees: f64) -> i32 {
    if !degrees.is_finite() {
        return 0;
    }
    ((4.5 - degrees / 90.) as i32).rem_euclid(4)
}

/// FFmpeg codec name and clockwise display rotation in quarter turns.
pub(crate) fn track_codec(source: &Source, id: i32, kind: Kind) -> Option<(String, i32)> {
    let raw = track_info(source, id, kind)?;
    // SAFETY: `query_info` succeeded, so `raw.name` is either NULL or a static
    // NUL-terminated FFmpeg codec name.
    Some((unsafe { cstr_lossy(raw.name) }, quarter_turns(raw.rotation)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_rotation() {
        assert_eq!(
            [0., -90., 180., 89.99, f64::NAN].map(quarter_turns),
            [0, 1, 2, 3, 0]
        );
    }

    #[test]
    fn cstr_lossy_handles_null_and_invalid_utf8() {
        // SAFETY: `cstr_lossy` explicitly accepts NULL.
        assert_eq!(unsafe { cstr_lossy(std::ptr::null()) }, "");
        let bytes = [b'o', b'k', 0xff, 0xfe, b'!', 0];
        // SAFETY: `bytes` is a valid, NUL-terminated stack array for the duration of the call.
        let s = unsafe { cstr_lossy(bytes.as_ptr().cast::<c_char>()) };
        assert_eq!(s, "ok\u{FFFD}\u{FFFD}!");
    }

    #[test]
    fn parse_variant_bitrate_matches_strtoll_safely() {
        assert_eq!(parse_variant_bitrate(""), 0);
        assert_eq!(parse_variant_bitrate("abc"), 0);
        assert_eq!(parse_variant_bitrate("2500000"), 2_500_000);
        assert_eq!(parse_variant_bitrate("  +128000bps"), 128_000);
        assert_eq!(parse_variant_bitrate("-42"), -42);
        assert_eq!(
            parse_variant_bitrate("99999999999999999999999999"),
            i64::MAX
        );
        assert_eq!(
            parse_variant_bitrate("-99999999999999999999999999"),
            i64::MIN
        );
    }
}
