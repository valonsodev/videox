//! Safe Rust media, track, chapter, and color metadata extraction.
//!
//! All C strings from untrusted media containers are decoded with lossy UTF-8
//! conversion (`CStr::to_string_lossy`) instead of `str::from_utf8_unchecked`,
//! and numeric metadata such as HLS `variant_bitrate` is parsed in Rust. The result
//! uses the shared [`MediaInfo`] types.

use crate::Source;
use crate::ffi::{AV_NOPTS_VALUE, RawInfo};
use std::{
    ffi::{CStr, c_char, c_int},
    time::Duration,
};
use videox_core::{
    AudioFormat, AudioTrackId, Chapter, MediaInfo, SourceColor, SubtitleFormat, SubtitleTrackId,
    Timestamp, Track, TrackKind, VideoFormat, VideoTrackId,
};

// Entry types reported by `video_info`. The first three are AVMediaType values.
const VIDEO: c_int = 0;
const AUDIO: c_int = 1;
const SUBTITLE: c_int = 3;
const CHAPTER: c_int = 100;

fn native_kind(kind: TrackKind) -> c_int {
    match kind {
        TrackKind::Video => VIDEO,
        TrackKind::Audio => AUDIO,
        TrackKind::Subtitle => SUBTITLE,
    }
}

/// Hardware or software decoder backend reported on a rendered frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    /// Whether decoding ran on a hardware decoder.
    #[must_use]
    pub const fn is_hardware(self) -> bool {
        !matches!(self, Self::Software)
    }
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

/// Leading digits of an HLS `variant_bitrate` tag. `None` when absent or zero.
fn parse_variant_bitrate(raw: &str) -> Option<u64> {
    let raw = raw.trim_start().trim_start_matches('+');
    let digits = raw.bytes().take_while(u8::is_ascii_digit).count();
    // Only an overlong number can fail to parse here.
    match &raw[..digits] {
        "" => None,
        digits => Some(digits.parse().unwrap_or(u64::MAX)).filter(|&n| n > 0),
    }
}

/// Owned copies of the strings in a [`RawInfo`], with blank tags as `None`.
struct Strings {
    name: String,
    language: Option<String>,
    title: Option<String>,
    variant_bitrate: Option<u64>,
}

impl Strings {
    /// # Safety
    /// `video_info` must have filled `raw` from a source that is still alive.
    unsafe fn new(raw: &RawInfo) -> Self {
        // SAFETY: Each pointer is NULL or a NUL-terminated string owned by the
        // caller's live, unmutated `AVFormatContext`.
        let [name, language, title, bitrate] = unsafe {
            [raw.name, raw.language, raw.title, raw.variant_bitrate].map(|p| cstr_lossy(p))
        };
        Self {
            name,
            language: Some(language).filter(|s| !s.trim().is_empty()),
            title: Some(title).filter(|s| !s.trim().is_empty()),
            variant_bitrate: parse_variant_bitrate(&bitrate),
        }
    }
}

fn dimension(n: c_int) -> u32 {
    u32::try_from(n).unwrap_or(0)
}

fn color(raw: &RawInfo) -> SourceColor {
    SourceColor {
        depth: u8::try_from(raw.depth).unwrap_or(0),
        primaries: raw.primaries,
        transfer: raw.transfer,
        matrix: raw.matrix,
        range: raw.range,
    }
}

fn video_format(raw: &RawInfo) -> VideoFormat {
    VideoFormat {
        width: dimension(raw.width),
        height: dimension(raw.height),
        pixel_aspect: if raw.sar_num > 0 && raw.sar_den > 0 {
            f64::from(raw.sar_num) / f64::from(raw.sar_den)
        } else {
            1.0
        },
        rotation: quarter_turns(raw.rotation) * 90,
        color: color(raw),
    }
}

pub(crate) fn build_media_info(source: &Source) -> MediaInfo {
    let mut raw = RawInfo::default();
    if !source.query_info(-1, &mut raw) {
        return MediaInfo::default();
    }
    // SAFETY: `query_info` just filled `raw`, and `source` outlives this call.
    let container = unsafe { Strings::new(&raw) };
    let duration = u64::try_from(raw.duration).ok().filter(|&d| d > 0);
    let mut info = MediaInfo {
        title: container.title,
        duration: duration.map(Duration::from_micros),
        // HLS VOD seeks by segment even when HTTP cannot seek the playlist.
        seekable: if container.name == "hls" {
            duration.is_some()
        } else {
            raw.id != 0
        },
        format: container.name,
        ..MediaInfo::default()
    };
    for entry in 0..=c_int::MAX {
        if !source.query_info(entry, &mut raw) {
            break;
        }
        // SAFETY: `query_info` just filled `raw`, and `source` outlives this call.
        let strings = unsafe { Strings::new(&raw) };
        let index = raw.id.unsigned_abs();
        macro_rules! track {
            ($id:ident, $format:expr) => {
                Track {
                    id: $id::from_index(index),
                    codec: strings.name,
                    language: strings.language,
                    title: strings.title,
                    bitrate: strings.variant_bitrate,
                    is_default: raw.is_default != 0,
                    is_forced: raw.is_forced != 0,
                    format: $format,
                }
            };
        }
        match raw.kind {
            VIDEO => info.video.push(track!(VideoTrackId, video_format(&raw))),
            AUDIO => info.audio.push(track!(
                AudioTrackId,
                AudioFormat {
                    sample_rate: dimension(raw.sample_rate),
                    channels: u16::try_from(raw.channels).unwrap_or(0),
                }
            )),
            SUBTITLE => info.subtitles.push(track!(
                SubtitleTrackId,
                match raw.subtitle_format {
                    0 => SubtitleFormat::Text,
                    1 => SubtitleFormat::Styled,
                    _ => SubtitleFormat::Picture,
                }
            )),
            CHAPTER if raw.start != AV_NOPTS_VALUE => {
                let start = raw.start.saturating_sub(source.origin);
                info.chapters.push(Chapter {
                    title: strings.title,
                    start: Timestamp::from_micros(start),
                    end: Timestamp::from_micros(start.saturating_add(raw.duration.max(0))),
                });
            }
            _ => {}
        }
    }
    info
}

fn track_info(source: &Source, index: u32, kind: TrackKind) -> Option<RawInfo> {
    let mut raw = RawInfo::default();
    let entry = c_int::try_from(index).ok()?;
    (source.query_info(entry, &mut raw) && raw.kind == native_kind(kind)).then_some(raw)
}

pub(crate) fn has_track(source: &Source, index: u32, kind: TrackKind) -> bool {
    track_info(source, index, kind).is_some()
}

fn quarter_turns(degrees: f64) -> u16 {
    if !degrees.is_finite() {
        return 0;
    }
    ((4.5 - degrees / 90.) as i32).rem_euclid(4) as u16
}

/// What a decoder needs to know about its stream before opening.
pub(crate) struct CodecInfo {
    /// FFmpeg codec name.
    #[cfg_attr(
        any(windows, target_os = "macos"),
        expect(dead_code, reason = "only Vulkan picks a decoder by codec")
    )]
    pub name: String,
    /// Clockwise display rotation in quarter turns.
    pub turns: u16,
    pub width: u32,
    pub height: u32,
}

pub(crate) fn codec_info(source: &Source, index: u32, kind: TrackKind) -> Option<CodecInfo> {
    let raw = track_info(source, index, kind)?;
    Some(CodecInfo {
        // SAFETY: `query_info` succeeded, so `raw.name` is either NULL or a static
        // NUL-terminated FFmpeg codec name.
        name: unsafe { cstr_lossy(raw.name) },
        turns: quarter_turns(raw.rotation),
        width: dimension(raw.width),
        height: dimension(raw.height),
    })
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
    fn variant_bitrate_tags() {
        for (tag, expected) in [
            ("", None),
            ("abc", None),
            ("0", None),
            ("-42", None),
            ("2500000", Some(2_500_000)),
            ("  +128000bps", Some(128_000)),
            ("99999999999999999999999999", Some(u64::MAX)),
        ] {
            assert_eq!(parse_variant_bitrate(tag), expected, "{tag:?}");
        }
    }
}
