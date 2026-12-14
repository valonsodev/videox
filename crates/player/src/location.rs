//! Media locations and HTTP request headers.

use crate::Error;
use std::{
    fmt,
    path::{Path, PathBuf},
};

#[derive(Clone, PartialEq, Eq, Hash)]
enum Inner {
    Url(String),
    File(PathBuf),
}

/// A media input, either a URL understood by FFmpeg or a local file path.
///
/// Strings are passed to FFmpeg unchanged, so plain path strings keep working.
/// [`Path`] and [`PathBuf`] values always open a local file, even when the
/// name looks like a URL or contains a colon. `Debug` hides URL credentials,
/// query strings, and fragments.
///
/// ```no_run
/// use std::path::Path;
/// use wgpu_video::{Location, Player};
///
/// let local = Player::open(Path::new("movies/clip.mkv"))?;
/// let remote = Player::open("https://example.com/stream.m3u8")?;
/// assert_eq!(
///     format!("{:?}", Location::url("https://user:secret@example.com/a.mp4?token=1")),
///     r#"Url("https://***@example.com/a.mp4?***")"#,
/// );
/// # Ok::<(), wgpu_video::Error>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Location(Inner);

impl Location {
    /// An FFmpeg URL such as `https://…`, or a plain path string.
    #[must_use]
    pub fn url(url: impl Into<String>) -> Self {
        Self(Inner::Url(url.into()))
    }
    /// A local file, opened with FFmpeg's `file:` protocol.
    #[must_use]
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self(Inner::File(path.into()))
    }
    /// The local path, for locations created from a path.
    #[must_use]
    pub fn as_path(&self) -> Option<&Path> {
        match &self.0 {
            Inner::File(path) => Some(path),
            Inner::Url(_) => None,
        }
    }
    /// The URL, for locations created from a string.
    #[must_use]
    pub fn as_url(&self) -> Option<&str> {
        match &self.0 {
            Inner::Url(url) => Some(url),
            Inner::File(_) => None,
        }
    }

    pub(crate) fn to_ffmpeg(&self) -> Result<String, Error> {
        match &self.0 {
            Inner::Url(url) => Ok(url.clone()),
            Inner::File(path) => path
                .to_str()
                .map(|path| format!("file:{path}"))
                .ok_or_else(|| Error::InvalidPath(path.clone())),
        }
    }
}

impl fmt::Debug for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Inner::Url(url) => f.debug_tuple("Url").field(&redact(url)).finish(),
            Inner::File(path) => f.debug_tuple("File").field(path).finish(),
        }
    }
}

// Keep scheme, host and path. Hide user info, query and fragment, which
// commonly carry credentials or signed tokens.
fn redact(url: &str) -> String {
    let (base, hidden) = match url.find(['?', '#']) {
        Some(i) => (&url[..i], true),
        None => (url, false),
    };
    let mut out = match base.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(end);
            match authority.rsplit_once('@') {
                Some((_, host)) => format!("{scheme}://***@{host}{path}"),
                None => base.to_owned(),
            }
        }
        None => base.to_owned(),
    };
    if hidden {
        out.push_str("?***");
    }
    out
}

impl From<&str> for Location {
    fn from(url: &str) -> Self {
        Self::url(url)
    }
}
impl From<String> for Location {
    fn from(url: String) -> Self {
        Self::url(url)
    }
}
impl From<&String> for Location {
    fn from(url: &String) -> Self {
        Self::url(url.as_str())
    }
}
impl From<&Path> for Location {
    fn from(path: &Path) -> Self {
        Self::file(path)
    }
}
impl From<PathBuf> for Location {
    fn from(path: PathBuf) -> Self {
        Self::file(path)
    }
}
impl From<&PathBuf> for Location {
    fn from(path: &PathBuf) -> Self {
        Self::file(path.as_path())
    }
}
impl From<&Location> for Location {
    fn from(location: &Location) -> Self {
        location.clone()
    }
}

/// Extra HTTP(S) request headers. FFmpeg also sends them for HLS playlists
/// and segments. `Debug` lists header names but never values.
///
/// ```
/// use wgpu_video::Headers;
///
/// let headers = Headers::new().with("Authorization", "Bearer secret")?;
/// assert_eq!(format!("{headers:?}"), r#"Headers {"Authorization": "<redacted>"}"#);
/// assert!(Headers::new().with("Bad\r\nName", "x").is_err());
/// # Ok::<(), wgpu_video::Error>(())
/// ```
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Headers(Vec<(String, String)>);

impl Headers {
    /// No headers.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Append a header. Repeated names are sent repeatedly.
    pub fn insert(
        &mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<&mut Self, Error> {
        let (name, value) = (name.into(), value.into());
        let token = |c: char| c.is_ascii_graphic() && !"()<>@,;:\\\"/[]?={}".contains(c);
        if name.is_empty() || !name.chars().all(token) {
            return Err(Error::InvalidHeader(name));
        }
        if value.contains(['\r', '\n', '\0']) {
            return Err(Error::InvalidHeader(name));
        }
        self.0.push((name, value));
        Ok(self)
    }
    /// Builder form of [`insert`](Self::insert).
    pub fn with(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<Self, Error> {
        self.insert(name, value)?;
        Ok(self)
    }
    /// Header names in insertion order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(name, _)| name.as_str())
    }
    /// Number of header lines.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }
    /// Whether no headers are set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn to_ffmpeg(&self) -> Option<String> {
        (!self.is_empty()).then(|| {
            self.0
                .iter()
                .map(|(name, value)| format!("{name}: {value}\r\n"))
                .collect()
        })
    }
}

impl fmt::Debug for Headers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Headers ")?;
        f.debug_map()
            .entries(self.names().map(|name| (name, "<redacted>")))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_and_encoding() {
        assert_eq!(
            redact("https://example.com/a.m3u8"),
            "https://example.com/a.m3u8"
        );
        assert_eq!(redact("http://u:p@h:8/x?y#z"), "http://***@h:8/x?***");
        assert_eq!(redact("movie.mkv#t"), "movie.mkv?***");
        assert_eq!(
            Location::file("a:b.mkv").to_ffmpeg().unwrap(),
            "file:a:b.mkv"
        );
        assert_eq!(Location::from("a.mkv").to_ffmpeg().unwrap(), "a.mkv");
        let h = Headers::new()
            .with("X-A", "1")
            .unwrap()
            .with("X-B", "two words")
            .unwrap();
        assert_eq!(h.to_ffmpeg().unwrap(), "X-A: 1\r\nX-B: two words\r\n");
        assert_eq!(Headers::new().to_ffmpeg(), None);
        assert!(Headers::new().with("", "x").is_err());
        assert!(Headers::new().with("X", "a\nb").is_err());
        assert!(Headers::new().with("X: y", "z").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"\xff.mkv"));
        assert!(matches!(
            Location::from(path).to_ffmpeg(),
            Err(Error::InvalidPath(_))
        ));
    }
}
