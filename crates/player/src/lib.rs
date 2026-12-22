//! Video playback for applications that own their render loop.
//!
//! Open a file or URL with [`Player::open`] for CPU RGBA frames, or use
//! [`Player::builder`] to pass a native GPU device, HTTP headers, or a wake
//! callback. Call [`Player::prepare_frame`] on redraw. Use [`thumbnail`] for
//! seek previews that leave the playhead in place.
//!
//! ```no_run
//! use std::path::Path;
//! use videox::{Event, Player};
//!
//! let mut player = Player::builder(Path::new("movie.mkv")).audio(false).open()?;
//! player.play();
//! // On each redraw, keep the previous image if no new frame is due.
//! if let Some((_id, frame)) = player.prepare_frame(Default::default()) {
//!     println!("{}x{} at {}", frame.width, frame.height, frame.pts);
//! }
//! while let Some(event) = player.event() {
//!     if let Event::Error(error) = event {
//!         return Err(error.into());
//!     }
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [`Player::info`] lists the tracks. Each kind has its own ID type, so an audio
//! track cannot be selected as video.
//!
//! ```no_run
//! # let mut player = videox::Player::open("movie.mkv")?;
//! let english = player
//!     .info()
//!     .audio
//!     .iter()
//!     .find(|track| track.language.as_deref() == Some("eng"))
//!     .map(|track| track.id);
//! player.select_audio(english)?;
//! # Ok::<(), videox::Error>(())
//! ```
//!
//! ```compile_fail,E0308
//! # fn f(player: &mut videox::Player) {
//! let audio = videox::AudioTrackId::from_index(1);
//! player.select_video(audio);
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod audio;
mod builder;
mod error;
mod event;
mod location;
mod player;
mod settings;
mod state;
pub mod thumbnail;
mod worker;

pub use builder::PlayerBuilder;
pub use error::{Error, MediaError, PlaybackError};
pub use event::{Event, PlaybackStats};
pub use location::{Headers, Location};
pub use player::{Player, Quality};
pub use videox_core::{
    AudioFormat, AudioTrack, AudioTrackId, Chapter, Feedback, MediaInfo, PresentationTiming,
    Selection, SourceColor, SubtitleDelay, SubtitleFormat, SubtitleTrack, SubtitleTrackId,
    Timestamp, Track, TrackKind, Variant, VideoFormat, VideoTrack, VideoTrackId,
};
pub use videox_native::{
    DecodePath, DecoderKind, Device, Frame, GpuFrame, Pixels, RenderCost, SubtitleAlign,
    SubtitleBounds, SubtitleColor, SubtitleEdge, SubtitlePosition, SubtitleStyle,
};
