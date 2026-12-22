//! Player configuration.

use crate::{Error, Headers, Location, Player, settings::RenderSettings, worker::Wake};
use std::{fmt, sync::Arc};
use videox_native::{Device, SubtitleStyle};

pub(crate) struct Options {
    pub device: Option<Arc<Device>>,
    pub hdr: bool,
    pub audio: bool,
    pub wake: Wake,
    pub headers: Headers,
}

/// Configures and opens a [`Player`]. Create with [`Player::builder`].
///
/// ```no_run
/// use videox::{Headers, Player};
///
/// let headers = Headers::new().with("Authorization", "Bearer token")?;
/// let player = Player::builder("https://example.com/master.m3u8")
///     .headers(headers)
///     .audio(false)
///     .wake(|| { /* request a redraw */ })
///     .open()?;
/// # Ok::<(), videox::Error>(())
/// ```
#[must_use = "call `open` to create the player"]
pub struct PlayerBuilder {
    location: Location,
    options: Options,
    settings: RenderSettings,
}

impl PlayerBuilder {
    pub(crate) fn new(location: Location) -> Self {
        Self {
            location,
            options: Options {
                device: None,
                hdr: false,
                audio: true,
                wake: Arc::new(|| {}),
                headers: Headers::new(),
            },
            settings: RenderSettings::default(),
        }
    }
    /// Produce GPU frames on this native device. `None` (the default) produces
    /// RGBA8 frames.
    pub fn device(mut self, device: impl Into<Option<Arc<Device>>>) -> Self {
        self.options.device = device.into();
        self
    }
    /// Request BT.2100 PQ HDR GPU output (`RGBA16F`) when the device and source
    /// support it. Software RGBA fallbacks remain SDR. Defaults to `false`.
    pub fn hdr(mut self, hdr: bool) -> Self {
        self.options.hdr = hdr;
        self
    }
    /// Select an audio track and open the default audio output on startup.
    /// With `false`, neither happens until [`Player::select_audio`] or
    /// [`Player::select`] picks a track, which opens the output in the
    /// background. Defaults to `true`.
    pub fn audio(mut self, audio: bool) -> Self {
        self.options.audio = audio;
        self
    }
    /// Called from worker threads when a new frame or event is ready. Request a
    /// redraw and return.
    pub fn wake(mut self, wake: impl Fn() + Send + Sync + 'static) -> Self {
        self.options.wake = Arc::new(wake);
        self
    }
    /// Extra HTTP(S) request headers, also sent for HLS playlists and segments.
    pub fn headers(mut self, headers: Headers) -> Self {
        self.options.headers = headers;
        self
    }
    /// Viewer style for plain text subtitles, applied from the first frame.
    /// See [`Player::set_subtitle_style`].
    pub fn subtitle_style(mut self, style: impl Into<Option<SubtitleStyle>>) -> Self {
        self.settings.subtitle_style = style.into();
        self
    }
    /// Probe the source synchronously and start the paused playback workers.
    /// Call on a loader thread for network sources. Decoding, seeking and
    /// subsequent reads are asynchronous. Call [`Player::play`] to advance.
    pub fn open(self) -> Result<Player, Error> {
        Player::start(self.location, self.options, self.settings)
    }
}

impl fmt::Debug for PlayerBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlayerBuilder")
            .field("location", &self.location)
            .field("device", &self.options.device.is_some())
            .field("hdr", &self.options.hdr)
            .field("audio", &self.options.audio)
            .field("headers", &self.options.headers)
            .field("subtitle_style", &self.settings.subtitle_style)
            .finish_non_exhaustive()
    }
}
