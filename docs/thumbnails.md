# Seek-bar thumbnails

Use `videox::thumbnail` to preview a seekable file, HTTP resource, or HLS VOD stream without moving the playhead.

Previews start on demand. `player.thumbnail_decoder()` and `player.thumbnails()` copy the location, video track ID, native device, and HTTP headers. Create a new decoder when the track or device changes. The decoder prefers hardware decoding and falls back to software decoding or CPU RGBA8 as needed.

```rust
use std::time::Duration;
use videox::thumbnail::{Size, ThumbnailRequest};

// Run once on a loader thread. The first render initializes GPU pipelines.
let mut decoder = player.thumbnail_decoder();
decoder.prewarm(Duration::ZERO, Size::default())?;
let mut previews = decoder.into_worker(wake)?;

// On pointer movement. The UI thread never blocks on a seek.
let request = ThumbnailRequest::at(Duration::from_millis(42_500));
let id = previews.request(request)?;

// On redraw. Keep showing the previous texture when nothing new is ready.
if let Some(done) = previews.poll().filter(|done| done.id == id) {
    let frame = done.result?;
    let actual_us = frame.pts;
    let texture = output.texture(frame)?;
    // Store the texture in your UI state.
}

// Optional accurate pass once the pointer settles.
let id = previews.request(request.accurate())?;

// On pointer leave, hide the preview and discard unfinished work.
previews.cancel();
```

Skip `prewarm` to defer startup until the first request. To warm up without a loader thread, send a `request` before the first hover. Calling `open()` alone reads metadata without decoding a frame.

For standalone previews, use `ThumbnailDecoder::new(location)` for packed SDR RGBA8 or `ThumbnailDecoder::builder(location).device(output.native()).build()` for GPU output. Software decoding uses four slice threads by default. To limit it to one, call `.threads(std::num::NonZeroU16::MIN)`.

## Pregenerated preview tracks

To speed up scrubbing through high-bitrate video, supply a smaller video with the same timeline. For SDR files, `cargo xtask thumbnail-track` creates a Matroska file with one JPEG per keyframe from the first video track. It fits each image inside 240 × 135 pixels, preserves keyframe timing, and refuses to overwrite an existing file.

```sh
cargo xtask thumbnail-track movie.mkv movie-previews.mkv
cargo run -p videox --example thumbnails -- movie.mkv movie-previews.mkv
```

```rust
use videox::thumbnail::ThumbnailDecoder;

let decoder = player
    .thumbnails()
    .preview_track(ThumbnailDecoder::builder("movie-previews.mkv"))
    .build();
let mut previews = decoder.into_worker(wake)?;
```

`Precision::Fast` opens the preview track on demand. If it fails, you get an error without fetching the original stream. `Precision::Accurate` uses the original video.

For an embedded preview stream, pass `ThumbnailDecoder::builder(location).video(preview_id)` to `preview_track`. Set headers, device, and thread count on the preview builder. Remote previews use extra bandwidth and never inherit credentials from the main stream.

## Reusing pictures and host caching

Fast requests for the same keyframe reuse the decoded picture even if you change the output size. Each call returns an independent `FrameLease`.

To cache rendered frames, call `prepare` on a loader thread. It may seek and read one compressed packet. Look up `prepared.key()` in your cache and call `prepared.render()` on a miss to continue from that packet. The [headless example](../crates/player/examples/thumbnails.rs) uses `prepare_with_cancel` to share a bounded cache between a filmstrip and a worker.

`ThumbnailKey` holds the `VideoTrackId`, packet `Timestamp`, byte offset, and resolved dimensions. Scope host caches to the source version, preview track, and device. Accurate requests and packets without a reliable key return `None` and should be rendered directly. Hosts can cache CPU images, imported textures, or atlas entries. A 240 by 135 RGBA image uses 129,600 bytes before texture allocator overhead. Bound retained GPU textures so underlying GPU slots can return to the pool.

## Scheduling and cancellation

A `ThumbnailWorker` runs one request at a time and stores one pending request and one unread result. A new position replaces the pending request and cancels an active `Accurate` request. Fast requests finish even while you drag. Repeating an active or pending request returns the same `RequestId`.

Superseded IDs never produce a result. A wake callback can arrive after `cancel()`, so check `poll()` before drawing. Call `player.seek()` separately when the user commits a seek.

## Precision, sizing, and rotation

`Precision::Fast` returns the first decodable picture after a backward seek, which can sit seconds from the target when keyframes are sparse. `Precision::Accurate` decodes through the target position and uses a lookahead picture to handle variable frame durations. Positions before the first picture or after the last return the nearest available picture. Requests accept `Duration` or `Timestamp`, and `FrameLease.pts` is in microseconds.

The default `Size::Fit(240, 135)` preserves display aspect ratio with no padding. `Size::Exact(w, h)` stretches to exact dimensions. `Size::Original` computes native dimensions adjusted for sample aspect ratio and rotation. Output dimensions must be in `1..=16384`.

Thumbnails exclude audio and subtitles. Every backend applies rotation, so draw the preview without applying `Track::rotation` again.

## Prefetch and custom providers

For filmstrips, call `decoder.extract(request)?` on your own thread in ascending timestamp order so nearby accurate requests can reuse decoded pictures. `decoder.stats()` counts seeks, decoded frames, rendered frames, and keyframe reuse across both inputs.

`ThumbnailWorker::with_provider(wake, move |request, cancel| { ... })` runs a custom stateful provider returning `Result<T, E>` where `T` and `E` are `Send + 'static`. Use it for sprite sheets, remote preview services, or host-side caching. Call `cancel.check()?` or inspect `cancel.is_cancelled()` between expensive steps, or pass `cancel` into `decoder.extract_with_cancel` or `decoder.prepare_with_cancel`. Dropping the worker signals cancellation and shutdown without blocking on an uncooperative provider thread.
