# Migration guide

These examples show how to update code that used the earlier API. The snippets use `player: &mut Player` and `output: &Output` where needed. Code using `?` can run inside a function returning `anyhow::Result<()>`.

## Moving from wgpu-video to videox

Change the Git URL to `https://github.com/valonsodev/videox.git`. Replace the `wgpu-video` prefix in Cargo dependencies with `videox` and the `wgpu_video` prefix in Rust imports with `videox`. For example, `wgpu_video_wgpu::wgpu31` becomes `videox_wgpu::wgpu31`.

Rename `WGPU_VIDEO_QUEUE` to `VIDEOX_QUEUE` and `WGPU_VIDEO_DECODER` to `VIDEOX_DECODER` in launch scripts and environment settings. Their values are unchanged.

## Bridge crate and imports

The workspace replaced `wgpu-video-gpu`, `wgpu-video-wgpu30`, and `wgpu-video-wgpu31` with one bridge crate named `videox-wgpu`. It has no default features. Enable `wgpu30`, `wgpu31`, or both, then import from the matching version module. `Device`, `FrameLease`, `GpuFrame`, and `Pixels` are re-exported directly from `videox`.

```toml
[dependencies]
anyhow = "1"
videox = { git = "https://github.com/valonsodev/videox.git" }
videox-wgpu = { git = "https://github.com/valonsodev/videox.git", features = ["wgpu31"] }
# Only needed for the low-level decoder examples
videox-native = { git = "https://github.com/valonsodev/videox.git" }
```

```rust
use videox_wgpu::wgpu31::{Blitter, Output, wgpu};
```

For `wgpu` 30, change `wgpu31` to `wgpu30` in both the manifest and the import path. When a workspace uses both versions, enable both features and import each version from its own module.

## Player configuration and locations

`Player::with_options` and `Options` were replaced by `Player::builder`. Both `Player::open` and `Player::builder` accept any `impl Into<Location>`, including `&str`, `String`, `&Path`, and `PathBuf`. Passing a `Path` or `PathBuf` wraps the path with FFmpeg's `file:` protocol so local filenames containing colons open safely. Raw CRLF header strings were replaced by the validated `Headers` type. `Debug` on `Location` and `Headers` hides credentials, query strings, fragments, and header values.

```rust
use std::path::Path;
use videox::{Headers, Player};

let local = Player::open(Path::new("clip:01.mkv"))?;

let headers = Headers::new().with("Authorization", "Bearer token")?;
let mut remote = Player::builder("https://example.com/master.m3u8")
    .headers(headers)
    .device(output.native())
    .hdr(false)
    .audio(true)
    .wake(|| { /* request a redraw */ })
    .open()?;
```

External subtitles moved from `Player::external_subtitles(Option<String>)` to three methods. Call `set_external_subtitles(path)` to load a local file up to 32 MiB, `clear_external_subtitles()` to unload it, and `external_subtitles()` to inspect the active path.

## Typed track IDs and selections

Raw `i32` stream indices and `-1` sentinels in `Selection`, `Quality`, `Event::QualityChanged`, and `Player::variants` were replaced by `VideoTrackId`, `AudioTrackId`, and `SubtitleTrackId`. Import `MediaInfoExt` to list tracks by kind. `Selection` holds a required `video` ID and `Option` fields for `audio` and `subtitle`, where `None` disables the track. `Quality::Track(i32)` became `Quality::Fixed(VideoTrackId)`, and `variants()` now returns `Vec<Variant>` with typed `track` and `u64` `bitrate` fields.

```rust
use videox::{MediaInfoExt, Quality};

let second_audio = player.info().audio_tracks().nth(1).map(|(id, _)| id);
player.select_audio(second_audio)?;
player.select_subtitle(None)?;

if let Some(variant) = player.variants().first() {
    player.set_quality(Quality::Fixed(variant.track))?;
}
```

Use `Player::select_video` to switch video tracks directly, or edit the `Selection` returned by `player.selection()` and pass it to `player.select`. Track IDs are validated against the open `MediaInfo` when selected.

## Typed errors and non-exhaustive enums

`Player` and `videox::thumbnail` methods now return `Result<_, videox::Error>` where earlier code returned `anyhow::Error`. FFmpeg, GPU, and I/O failures sit inside `MediaError`, which keeps the cause chain and exposes `is_invalid_data()`.

`Path` was renamed to `DecodePath`, `Event::Path` became `Event::DecodePath`, and `Event::Error(String)` became `Event::Error(PlaybackError)`. `PlaybackError` distinguishes `Setup`, `Input`, `Video`, and `WorkerStopped` failures while preserving the underlying `MediaError`.

`Error`, `PlaybackError`, `Event`, `PlaybackStats`, `DecodePath`, `Quality`, `Variant`, `Precision`, `Size`, `ThumbnailRequest`, `ThumbnailStats`, `ThumbnailKey`, and `ThumbnailResult` are now `#[non_exhaustive]`. Add a wildcard arm when matching them and use builders or constructors to create requests.

```rust
use videox::{Event, PlaybackError};

while let Some(event) = player.event() {
    match event {
        Event::Error(PlaybackError::Input(err)) if err.is_invalid_data() => {
            // Repeated corrupt packets reached the retry limit.
        }
        Event::Error(err) => return Err(err.into()),
        Event::DecodePath(path) => {
            let _ = path;
        }
        Event::QualityChanged(track) => {
            let _ = track;
        }
        _ => {}
    }
}
```

## Timing and playback cancellation

`Player::seek` now accepts any `impl Into<Timestamp>`, so both `Duration` and signed `Timestamp` values work. `Player::position` returns a nonnegative `Timestamp` where it previously returned `Duration`. `Player::set_subtitle_delay` accepts `impl Into<SubtitleDelay>`, clamped to plus or minus 24 hours, with a matching `subtitle_delay()` getter. Raw `FrameLease.pts`, `FrameLease.duration`, and `MediaInfo` chapter and track fields remain plain `i64` microseconds. Wrap them with `Timestamp::from_micros` when needed.

```rust
use std::time::Duration;
use videox::{SubtitleDelay, Timestamp};

player.seek(Duration::from_secs(10))?;
player.seek(Timestamp::from_millis(12_500))?;
let position_us = player.position().as_micros();
player.set_subtitle_delay(SubtitleDelay::earlier(Duration::from_millis(250)));
```

Pending playback restarts from rapid seeks or reconfigurations are now coalesced into a single bounded slot, replacing superseded work before it runs. Calling `play()` or restarting playback cancels any pending `step_forward()`.

## Thumbnail builder and cancellation

`ThumbnailOptions` and `ThumbnailDecoder::with_preview_track` were replaced by `ThumbnailDecoder::builder`, `Player::thumbnails`, and `ThumbnailRequest::at`. `ThumbnailDecoder::new(location)` now takes only the location and uses default settings. `ThumbnailBuilder::threads` takes a `NonZeroU16` (defaulting to 4). `ThumbnailKey.video` is now a `VideoTrackId` and `ThumbnailKey.pts` is a `Timestamp`.

`ThumbnailWorker<T, E = Error>` and `ThumbnailResult<T, E = Error>` now carry a typed error parameter `E`. Cancelled requests return `Error::Cancelled`, checked with `error.is_cancelled()`. Inside custom providers passed to `ThumbnailWorker::with_provider`, call `cancel.check()?` between expensive steps to exit with `Error::Cancelled`.

```rust
use std::{num::NonZeroU16, time::Duration};
use videox::thumbnail::{ThumbnailDecoder, ThumbnailRequest};

let mut decoder = ThumbnailDecoder::builder("movie.mkv")
    .threads(NonZeroU16::MIN)
    .preview_track(ThumbnailDecoder::builder("movie-previews.mkv"))
    .build();
let frame = decoder.extract(ThumbnailRequest::at(Duration::from_secs(5)).accurate())?;
```

## Native decoder split, `Packet::stream()`, and immutable `send`

Applications using `videox-native` directly have four API changes.

1. The generic `Decoder` type was split into `VideoDecoder`, `AudioDecoder`, and `ThumbnailVideo`. `Source::video` and `Source::with_subtitles` return `VideoDecoder`. `Source::audio` returns `AudioDecoder`. `Source::thumbnail_video` returns `ThumbnailVideo`. `Source::seek_video` takes `&mut VideoDecoder` and rejects decoders opened from another `Source`.
2. `Packet.stream` is now private. Read it through `packet.stream()`. Every packet carries its source origin, and decoders reject packets from another source or stream.
3. `send` on `VideoDecoder`, `AudioDecoder`, and `ThumbnailVideo` now borrows `Option<&Packet>` immutably. Embedded subtitle packets go to `VideoDecoder::send_subtitle(&packet)` after checking `video.is_subtitle(&packet)`. Subtitles remain owned by the video decoder that composites them.
4. `AudioDecoder::receive()` returns `Result<Option<(i64, Vec<f32>)>>` directly, removing the separate `audio()` method. `VideoDecoder::flush()` and `AudioDecoder::flush()` take no boolean parameter. `VideoDecoder::flush()` discards embedded subtitle cues and retains cues loaded from a sidecar file.

```rust
use videox_native::{Kind, Source};

let mut source = Source::open("movie.mkv")?;
let info = source.info();
let video_id = info.first(Kind::Video).expect("video track");
let audio_id = info.first(Kind::Audio);
let sub_id = info.first(Kind::Subtitle).unwrap_or(-1);

let mut video = source.video(video_id, sub_id, None)?;
let mut audio = audio_id
    .map(|id| source.audio(id, 48_000, 2))
    .transpose()?;

while let Some(packet) = source.read()? {
    if packet.stream() == video_id {
        video.send(Some(&packet))?;
        while video.receive()?.is_some() {
            let _frame = video.render(false, 0)?;
        }
    } else if video.is_subtitle(&packet) {
        video.send_subtitle(&packet)?;
    } else if let Some(ref mut audio_dec) = audio
        && audio_id == Some(packet.stream())
    {
        audio_dec.send(Some(&packet))?;
        while let Some((_pts, _samples)) = audio_dec.receive()? {}
    }
}

video.send(None)?;
while video.receive()?.is_some() {
    let _frame = video.render(false, 0)?;
}
if let Some(ref mut audio_dec) = audio {
    audio_dec.send(None)?;
    while let Some((_pts, _samples)) = audio_dec.receive()? {}
}
```

`Source::interrupt()` now returns an `Interrupt` backed by a `Weak<AtomicBool>` decoupled from `AVFormatContext` ownership. `Source` is `Send` and `!Sync`, so a worker can cancel a blocked FFmpeg read without sharing the demuxer.
