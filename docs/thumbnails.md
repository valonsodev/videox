# Seek-bar thumbnails

Use `wgpu_video::thumbnail` to preview a seekable file, HTTP resource, or HLS VOD stream without moving the playhead. Opening a `Player` starts no thumbnail work. `player.thumbnail_decoder()` and `player.thumbnails()` copy the current location, video track ID, native device, and HTTP headers. The decoder prefers hardware decoding on that device and falls back to software decoding or CPU RGBA8 when needed. Create a fresh thumbnail decoder after switching tracks or replacing the graphics device.

```rust
use std::time::Duration;
use wgpu_video::thumbnail::{Size, ThumbnailRequest};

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

Skip `prewarm` for lazy startup. To warm up without a loader thread, submit an initial `request` to the worker before the first hover and display the returned image. Calling `open()` probes metadata without decoding or rendering a picture. For standalone previews without a player, call `ThumbnailDecoder::new(location)` for CPU output, or `ThumbnailDecoder::builder(location).device(output.native()).build()` for GPU output. Without a device, frames are packed SDR RGBA8. Software decoding defaults to 4 slice threads. Call `.threads(std::num::NonZeroU16::MIN)` to restrict CPU usage. Actual parallel speedup depends on the codec and bitstream.

## Pregenerated preview tracks

For fast scrubbing on high-bitrate media, pass a smaller seekable video with a matching timeline. The helper script below builds a Matroska file containing independent JPEG pictures from the first video track's keyframes, fitted inside 240 by 135 while preserving variable keyframe spacing. It refuses to overwrite an existing output file and expects an SDR source.

```sh
scripts/thumbnail-track.sh movie.mkv movie-previews.mkv
cargo run -p wgpu-video --example thumbnails -- movie.mkv movie-previews.mkv
```

```rust
use wgpu_video::thumbnail::ThumbnailDecoder;

let decoder = player
    .thumbnails()
    .preview_track(ThumbnailDecoder::builder("movie-previews.mkv"))
    .build();
let mut previews = decoder.into_worker(wake)?;
```

`Precision::Fast` reads only the preview track, and `Precision::Accurate` reads the original video. Both inputs open lazily and independently, so a failed preview returns an error without fetching the original stream. For an embedded preview stream in the same file, pass `ThumbnailDecoder::builder(location).video(preview_id)` to `preview_track`. Preview headers, device, and thread count are configured on the preview builder itself so credentials from the main stream are never forwarded to another URL. A remote preview track uses extra bandwidth.

## Reusing pictures and host caching

Fast requests landing on the same identifiable key packet reuse the held decoded picture automatically, even when the requested output size changes. Every call returns an independent `FrameLease`. To skip rendering on repeated hits as well, call `prepare` on a loader thread, check `prepared.key()` in a host cache, and call `prepared.render()` only on a miss. `prepare` can seek and read one compressed packet, and `render` continues from that packet. The [headless example](../crates/player/examples/thumbnails.rs) shares a bounded cache between a filmstrip and a worker via `prepare_with_cancel`.

`ThumbnailKey` holds the `VideoTrackId`, packet `Timestamp`, byte offset, and resolved dimensions. Scope host caches to the source version, preview track, and device. Accurate requests and packets without a reliable key return `None` and should be rendered directly. Hosts can cache CPU images, imported textures, or atlas entries. A 240 by 135 RGBA image uses 129,600 bytes before texture allocator overhead. Bound retained GPU textures so underlying GPU slots can return to the pool.

## Scheduling and cancellation

Each `ThumbnailWorker` runs one provider call at a time and holds one replaceable pending request and one unread result. Fast requests finish during continuous pointer movement so dragging does not starve previews. A new position replaces the pending request and cancels an active `Accurate` request. Submitting the same request that is already pending or active reuses its `RequestId`. Superseded IDs produce no completion. The wake callback runs outside the worker lock and can race `cancel()`, so always check `poll()`. Call `player.seek()` separately when the user commits a seek.

## Precision, sizing, and rotation

`Precision::Fast` returns the first decodable picture after a backward seek, which can sit seconds from the target when keyframes are sparse. `Precision::Accurate` decodes through the target position and uses a lookahead picture to handle variable frame durations. Positions before the first picture or after the last return the nearest available picture. Requests accept `Duration` or `Timestamp`, and `FrameLease.pts` is in microseconds.

The default `Size::Fit(240, 135)` preserves display aspect ratio with no padding. `Size::Exact(w, h)` stretches to exact dimensions. `Size::Original` computes native dimensions adjusted for sample aspect ratio and rotation. Output dimensions must be in `1..=16384`.

Thumbnails omit audio and subtitles and bake stream rotation into the rendered pixels on every backend (Vulkan, Direct3D 11, Metal, and CPU RGBA). Preview widgets can draw the resulting image upright without inspecting `Track::rotation`.

## Prefetch and custom providers

For filmstrips, call `decoder.extract(request)?` on your own thread in ascending timestamp order so nearby accurate requests can reuse decoded pictures. `decoder.stats()` counts seeks, decoded frames, rendered frames, and keyframe reuse across both inputs.

`ThumbnailWorker::with_provider(wake, move |request, cancel| { ... })` runs a custom stateful provider returning `Result<T, E>` where `T` and `E` are `Send + 'static`. Use it for sprite sheets, remote preview services, or host-side caching. Call `cancel.check()?` or inspect `cancel.is_cancelled()` between expensive steps, or pass `cancel` into `decoder.extract_with_cancel` or `decoder.prepare_with_cancel`. Dropping the worker signals cancellation and shutdown without blocking on an uncooperative provider thread.
