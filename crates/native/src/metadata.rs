//! Safe Rust media, track, chapter, and color metadata extraction.
//!
//! All C strings from untrusted media containers are decoded with lossy UTF-8
//! conversion (`CStr::to_string_lossy`) instead of `str::from_utf8_unchecked`,
//! and numeric metadata such as HLS `variant_bitrate` is parsed in Rust.

use crate::ffi::{self, NativeSource, RawInfo};
use std::ffi::{CStr, c_char};
use std::ptr::NonNull;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderKind {
    Software,
    VulkanVideo,
    Nvdec,
    Vaapi,
    D3d11va,
    VideoToolbox,
}

impl DecoderKind {
    pub(crate) fn from_native(code: i32) -> Self {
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

/// Original bit depth and FFmpeg colour identifiers, before conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceColor {
    pub depth: i32,
    pub primaries: i32,
    pub transfer: i32,
    pub matrix: i32,
    pub range: i32,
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
    pub(crate) fn from_native(kind: i32) -> Self {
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

/// Converts a nullable C string to an owned UTF-8 `String` without UB on
/// invalid UTF-8 bytes from untrusted media containers.
pub(crate) unsafe fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: Caller guarantees `ptr` points to a valid NUL-terminated C string.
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

pub(crate) fn build_media_info(source: NonNull<NativeSource>) -> MediaInfo {
    let mut raw = RawInfo::default();
    unsafe { ffi::video_info(source.as_ptr(), -1, &mut raw) };
    let mut info = MediaInfo {
        title: unsafe { cstr_lossy(raw.title) },
        format: unsafe { cstr_lossy(raw.name) },
        duration: (raw.duration > 0).then_some(raw.duration),
        seekable: raw.id != 0,
        tracks: vec![],
        chapters: vec![],
    };
    for id in 0.. {
        if unsafe { ffi::video_info(source.as_ptr(), id, &mut raw) } == 0 {
            break;
        }
        let kind = Kind::from_native(raw.kind);
        let bitrate = if raw.variant_bitrate.is_null() {
            raw.bitrate
        } else {
            let tag = unsafe { cstr_lossy(raw.variant_bitrate) };
            parse_variant_bitrate(&tag)
        };
        let track = Track {
            id: raw.id,
            kind,
            width: u32::try_from(raw.width).unwrap_or(0),
            height: u32::try_from(raw.height).unwrap_or(0),
            sar_num: raw.sar_num,
            sar_den: raw.sar_den,
            rotation: raw.rotation,
            depth: raw.depth,
            primaries: raw.primaries,
            transfer: raw.transfer,
            matrix: raw.matrix,
            range: raw.range,
            start: raw.start,
            duration: raw.duration,
            bitrate,
            codec: unsafe { cstr_lossy(raw.name) },
            language: unsafe { cstr_lossy(raw.language) },
            title: unsafe { cstr_lossy(raw.title) },
        };
        if kind == Kind::Chapter {
            info.chapters.push(track);
        } else {
            info.tracks.push(track);
        }
    }
    info
}

pub(crate) fn has_track(source: NonNull<NativeSource>, id: i32, kind: Kind) -> bool {
    let mut raw = RawInfo::default();
    id >= 0
        && unsafe { ffi::video_info(source.as_ptr(), id, &mut raw) } != 0
        && Kind::from_native(raw.kind) == kind
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cstr_lossy_handles_null_and_invalid_utf8() {
        assert_eq!(unsafe { cstr_lossy(std::ptr::null()) }, "");
        let bytes = [b'o', b'k', 0xff, 0xfe, b'!', 0];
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
