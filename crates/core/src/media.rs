//! What a media source contains and which of its streams to decode.

use crate::Timestamp;
use std::{fmt, time::Duration};

/// The kind of a selectable track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKind {
    /// A video stream.
    Video,
    /// An audio stream.
    Audio,
    /// An embedded subtitle stream.
    Subtitle,
}

impl fmt::Display for TrackKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Subtitle => "subtitle",
        })
    }
}

macro_rules! track_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        ///
        /// Only meaningful for the source it was discovered in.
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(u32);

        impl $name {
            /// Wrap a container stream index. Unknown indices are rejected when used.
            #[must_use]
            pub const fn from_index(index: u32) -> Self {
                Self(index)
            }
            /// The container stream index.
            #[must_use]
            pub const fn index(self) -> u32 {
                self.0
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self.0)
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }
    };
}

track_id!(
    /// Identifies a video stream, including adaptive streaming variants.
    VideoTrackId
);
track_id!(
    /// Identifies an audio stream.
    AudioTrackId
);
track_id!(
    /// Identifies an embedded subtitle stream.
    SubtitleTrackId
);

/// One stream of a source. The kind is part of the type, so an audio track
/// always carries an [`AudioTrackId`] and an [`AudioFormat`].
///
/// Code that only needs the shared fields can stay generic:
///
/// ```
/// use videox_core::Track;
///
/// fn label<Id, Format>(track: &Track<Id, Format>) -> &str {
///     let name = track.title.as_deref().or(track.language.as_deref());
///     name.unwrap_or(&track.codec)
/// }
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Track<Id, Format> {
    /// Pass this to the player to select the track.
    pub id: Id,
    /// FFmpeg codec name, such as `hevc`.
    pub codec: String,
    /// Language tag from the container, usually ISO 639-2.
    pub language: Option<String>,
    /// Title tag from the container.
    pub title: Option<String>,
    /// Advertised bits per second. Set on adaptive streaming variants.
    pub bitrate: Option<u64>,
    /// Whether the container marks this track for playback by default.
    pub is_default: bool,
    /// Whether the container marks this track as forced, such as subtitles
    /// that only translate foreign dialogue.
    pub is_forced: bool,
    /// Properties specific to the kind of track.
    pub format: Format,
}

/// A video stream.
pub type VideoTrack = Track<VideoTrackId, VideoFormat>;
/// An audio stream.
pub type AudioTrack = Track<AudioTrackId, AudioFormat>;
/// An embedded subtitle stream.
pub type SubtitleTrack = Track<SubtitleTrackId, SubtitleFormat>;

/// Bit depth and FFmpeg color identifiers of the source, before conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SourceColor {
    /// Component bit depth, or `0` when unknown.
    pub depth: u8,
    /// FFmpeg `AVColorPrimaries` value.
    pub primaries: i32,
    /// FFmpeg `AVColorTransferCharacteristic` value.
    pub transfer: i32,
    /// FFmpeg `AVColorSpace` matrix value.
    pub matrix: i32,
    /// FFmpeg `AVColorRange` value.
    pub range: i32,
}

impl SourceColor {
    /// Whether the transfer function is PQ (HDR10, Dolby Vision) or HLG.
    #[must_use]
    pub const fn is_hdr(&self) -> bool {
        // AVCOL_TRC_SMPTE2084 and AVCOL_TRC_ARIB_STD_B67.
        matches!(self.transfer, 16 | 18)
    }
}

/// Picture geometry and color of a [`VideoTrack`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VideoFormat {
    /// Coded width in pixels.
    pub width: u32,
    /// Coded height in pixels.
    pub height: u32,
    /// Width of one coded pixel relative to its height. `1.0` for square pixels.
    pub pixel_aspect: f64,
    /// Clockwise rotation to apply during display: `0`, `90`, `180` or `270` degrees.
    pub rotation: u16,
    /// Bit depth and color identifiers.
    pub color: SourceColor,
}

impl VideoFormat {
    /// Whether [`rotation`](Self::rotation) swaps width and height.
    #[must_use]
    pub const fn is_sideways(&self) -> bool {
        !self.rotation.is_multiple_of(180)
    }
    /// Width divided by height as displayed, after pixel aspect and rotation.
    /// `None` when the dimensions are unknown.
    #[must_use]
    pub fn display_aspect(&self) -> Option<f32> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let coded = f64::from(self.width) * self.pixel_aspect / f64::from(self.height);
        Some(if self.is_sideways() {
            1.0 / coded
        } else {
            coded
        } as f32)
    }
    /// Pixel dimensions as displayed, after pixel aspect and rotation.
    #[must_use]
    pub fn display_size(&self) -> (u32, u32) {
        let width = (f64::from(self.width) * self.pixel_aspect).round() as u32;
        if self.is_sideways() {
            (self.height, width)
        } else {
            (width, self.height)
        }
    }
}

/// Sample layout of an [`AudioTrack`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AudioFormat {
    /// Samples per second, or `0` when unknown.
    pub sample_rate: u32,
    /// Number of channels, or `0` when unknown.
    pub channels: u16,
}

/// How a [`SubtitleTrack`] is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubtitleFormat {
    /// Plain text such as SRT or WebVTT. Viewer styles apply.
    Text,
    /// ASS or SSA, which keeps its author's styles.
    Styled,
    /// Pictures such as PGS or VobSub.
    Picture,
}

/// A named section of the timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chapter {
    /// Title tag from the container.
    pub title: Option<String>,
    /// First instant of the chapter.
    pub start: Timestamp,
    /// First instant after the chapter.
    pub end: Timestamp,
}

/// An adaptive streaming rendition, such as an HLS variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Variant {
    /// The video stream carrying this rendition.
    pub track: VideoTrackId,
    /// Advertised bitrate in bits per second.
    pub bitrate: u64,
}

/// Container metadata, tracks and chapters of a source.
///
/// ```
/// # fn pick(info: &videox_core::MediaInfo) -> Option<videox_core::AudioTrackId> {
/// let english = info
///     .audio
///     .iter()
///     .find(|track| track.language.as_deref() == Some("eng"))
///     .map(|track| track.id);
/// # english
/// # }
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaInfo {
    /// Title tag from the container.
    pub title: Option<String>,
    /// FFmpeg demuxer name, such as `matroska,webm`.
    pub format: String,
    /// Length of the longest stream, when known.
    pub duration: Option<Duration>,
    /// Whether the input supports random access.
    pub seekable: bool,
    /// Video tracks in container order, without attached cover art.
    pub video: Vec<VideoTrack>,
    /// Audio tracks in container order.
    pub audio: Vec<AudioTrack>,
    /// Embedded subtitle tracks in container order.
    pub subtitles: Vec<SubtitleTrack>,
    /// Chapters in container order.
    pub chapters: Vec<Chapter>,
}

impl MediaInfo {
    /// Look up a video track.
    #[must_use]
    pub fn video_track(&self, id: VideoTrackId) -> Option<&VideoTrack> {
        self.video.iter().find(|t| t.id == id)
    }
    /// Look up an audio track.
    #[must_use]
    pub fn audio_track(&self, id: AudioTrackId) -> Option<&AudioTrack> {
        self.audio.iter().find(|t| t.id == id)
    }
    /// Look up a subtitle track.
    #[must_use]
    pub fn subtitle_track(&self, id: SubtitleTrackId) -> Option<&SubtitleTrack> {
        self.subtitles.iter().find(|t| t.id == id)
    }
    /// Video tracks with an advertised bitrate, which adaptive streaming can
    /// switch between.
    pub fn variants(&self) -> impl Iterator<Item = Variant> {
        self.video.iter().filter_map(|t| {
            Some(Variant {
                track: t.id,
                bitrate: t.bitrate?,
            })
        })
    }
    /// The tracks a player starts with. Of each kind, that is the first track
    /// the container marks as default, or else the first track. `None` without
    /// a video track.
    #[must_use]
    pub fn default_selection(&self) -> Option<Selection> {
        fn pick<Id: Copy, F>(tracks: &[Track<Id, F>]) -> Option<Id> {
            let preferred = tracks.iter().find(|t| t.is_default);
            preferred.or(tracks.first()).map(|t| t.id)
        }
        Some(Selection {
            video: pick(&self.video)?,
            audio: pick(&self.audio),
            subtitle: pick(&self.subtitles),
        })
    }
}

/// The streams a player decodes. `None` disables a kind.
///
/// ```
/// use videox_core::{AudioTrackId, Selection, VideoTrackId};
///
/// let silent = Selection::new(VideoTrackId::from_index(0));
/// let dubbed = silent.with_audio(Some(AudioTrackId::from_index(2)));
/// assert_eq!(silent.audio, None);
/// assert_eq!(dubbed.video, silent.video);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    /// The decoded video stream. Video cannot be disabled.
    pub video: VideoTrackId,
    /// The audio stream, or `None` for silent playback.
    pub audio: Option<AudioTrackId>,
    /// The embedded subtitle stream, or `None` for no embedded subtitles.
    pub subtitle: Option<SubtitleTrackId>,
}

impl Selection {
    /// Video only, with audio and subtitles disabled.
    #[must_use]
    pub const fn new(video: VideoTrackId) -> Self {
        Self {
            video,
            audio: None,
            subtitle: None,
        }
    }
    /// Replace the audio stream.
    #[must_use]
    pub const fn with_audio(self, audio: Option<AudioTrackId>) -> Self {
        Self { audio, ..self }
    }
    /// Replace the embedded subtitle stream.
    #[must_use]
    pub const fn with_subtitle(self, subtitle: Option<SubtitleTrackId>) -> Self {
        Self { subtitle, ..self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track<Id, F>(id: Id, is_default: bool, format: F) -> Track<Id, F> {
        Track {
            id,
            codec: String::new(),
            language: None,
            title: None,
            bitrate: None,
            is_default,
            is_forced: false,
            format,
        }
    }

    #[test]
    fn default_selection_prefers_flagged_tracks() {
        let audio = |i, d| track(AudioTrackId::from_index(i), d, AudioFormat::default());
        let mut info = MediaInfo::default();
        assert_eq!(info.default_selection(), None);
        info.audio = vec![audio(1, false), audio(2, true), audio(3, true)];
        assert_eq!(info.default_selection(), None, "video is required");
        info.video = vec![track(
            VideoTrackId::from_index(0),
            false,
            VideoFormat::default(),
        )];
        let picked = info.default_selection().unwrap();
        assert_eq!(picked.video.index(), 0);
        assert_eq!(picked.audio.unwrap().index(), 2);
        assert_eq!(picked.subtitle, None);
        info.audio = vec![audio(1, false), audio(2, false)];
        assert_eq!(info.default_selection().unwrap().audio.unwrap().index(), 1);
    }

    #[test]
    fn display_geometry_applies_pixel_aspect_and_rotation() {
        let mut f = VideoFormat {
            width: 160,
            height: 120,
            pixel_aspect: 4.0 / 3.0,
            ..Default::default()
        };
        assert_eq!(f.display_size(), (213, 120));
        assert!((f.display_aspect().unwrap() - 16.0 / 9.0).abs() < 1e-6);
        f.rotation = 270;
        assert_eq!(f.display_size(), (120, 213));
        assert!((f.display_aspect().unwrap() - 9.0 / 16.0).abs() < 1e-6);
        f.height = 0;
        assert_eq!(f.display_aspect(), None);
    }

    #[test]
    fn hdr_transfers() {
        let color = |transfer| SourceColor {
            transfer,
            ..Default::default()
        };
        assert!(color(16).is_hdr() && color(18).is_hdr());
        assert!(!color(1).is_hdr() && !color(0).is_hdr());
    }

    #[test]
    fn ids_format_with_their_kind() {
        assert_eq!(
            format!("{:?}", AudioTrackId::from_index(7)),
            "AudioTrackId(7)"
        );
        assert_eq!(VideoTrackId::from_index(3).to_string(), "3");
    }
}
