# Seek-bar thumbnails

Use `videox::thumbnail` to preview a seekable file, HTTP resource, or HLS VOD stream without moving the playhead.

Previews start on demand. `player.thumbnails()` copies the location, video track ID, native device, and HTTP headers. Create a new decoder when the track or device changes. The decoder prefers hardware decoding and falls back to software decoding or CPU RGBA8 as needed.

```rust
use std::time::Duration;
use videox::thumbnail::{ThumbnailCache, ThumbnailRequest};

// Opens the source on the worker thread when the first request arrives.
let cache = ThumbnailCache::new(64);
let mut previews = player.thumbnails().build().into_cached_worker(&cache, wake)?;

// Optional. Warm up the decoder and GPU pipelines before the first hover.
previews.request(ThumbnailRequest::default())?;

// On pointer movement. The UI thread never blocks on a seek.
let request = ThumbnailRequest::at(Duration::from_millis(42_500));
let id = previews.request(request)?;

// On redraw. Keep showing the previous texture when nothing new is ready.
if let Some(done) = previews.poll().filter(|done| done.id == id) {
    let texture = done.result?.import(&cache, |frame| output.texture(frame))?;
    // Store the texture in your UI state.
}

// Optional accurate pass once the pointer settles.
let id = previews.request(request.accurate())?;

// On pointer leave, hide the preview and discard unfinished work.
previews.cancel();
```

`wake` is a closure that runs on the worker thread after each result. Request a redraw and return.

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
let mut previews = decoder.into_cached_worker(&cache, wake)?;
```

`Precision::Fast` opens the preview track on demand. If it fails, you get an error without fetching the original stream. `Precision::Accurate` uses the original video.

For an embedded preview stream, pass `ThumbnailDecoder::builder(location).video(preview_id)` to `preview_track`. Set headers, device, and thread count on the preview builder. Remote previews use extra bandwidth and never inherit credentials from the main stream.

## Reusing pictures and caching

`ThumbnailCache` keeps the most recently used host images by keyframe. `into_cached_worker` looks there before decoding, and `Thumbnail::import` calls your closure only for a new picture, then remembers the result. The image type only has to implement `Clone`. A `wgpu::Texture` works as is, and so does an `Arc` around a CPU image or atlas entry.

Use one cache per source version, preview track, and device, and `clear()` it when one of them changes. Accurate requests and packets without a reliable position are not cached. A 240 by 135 RGBA image uses 129,600 bytes before texture allocator overhead. Keep the capacity small enough that GPU slots can return to the decoder's pool.

To use your own cache, call `prepare(request, None)` on a loader thread. It may seek and read one compressed packet. Look up `prepared.key()`, and on a miss call `prepared.render()` to continue from that packet. The [headless example](../crates/player/examples/thumbnails.rs) shares one cache between a filmstrip and a worker.

Without a cache, `into_worker` returns plain frames. Fast requests for the same keyframe still reuse the decoded picture, even if you change the output size.

## Scheduling and cancellation

A `ThumbnailWorker` runs one request at a time and stores one pending request and one unread result. A new position replaces the pending request and cancels an active `Accurate` request. Fast requests finish even while you drag. Repeating an active or pending request returns the same `RequestId`.

Superseded IDs never produce a result. A wake callback can arrive after `cancel()`, so check `poll()` before drawing. Call `player.seek()` separately when the user commits a seek.

## Precision, sizing, and rotation

`Precision::Fast` returns the first decodable picture after a backward seek, which can sit seconds from the target when keyframes are sparse. `Precision::Accurate` decodes through the target position and uses a lookahead picture to handle variable frame durations. Positions before the first picture or after the last return the nearest available picture. Requests accept `Duration` or `Timestamp`, and `Frame::pts` tells which picture you got.

The default `Size::Fit(240, 135)` preserves display aspect ratio with no padding. `Size::Exact(w, h)` stretches to exact dimensions. `Size::Original` computes native dimensions adjusted for sample aspect ratio and rotation. Output dimensions must be in `1..=16384`.

Thumbnails exclude audio and subtitles. Every backend applies rotation, so draw the preview without applying the track's `rotation` again.

## Prefetch and custom providers

For filmstrips, call `decoder.extract(request)?` on your own thread in ascending timestamp order so nearby accurate requests can reuse decoded pictures. `decoder.stats()` counts seeks, decoded frames, rendered frames, and keyframe reuse across both inputs.

`ThumbnailWorker::spawn(wake, move |request, cancel| { ... })` runs a custom stateful provider returning `Result<T, E>` where `T` and `E` are `Send + 'static`. Use it for sprite sheets, remote preview services, or host-side caching. Call `cancel.check()?` or inspect `cancel.is_cancelled()` between expensive steps, or pass `cancel` to `decoder.prepare`. Dropping the worker signals cancellation and shutdown without blocking on an uncooperative provider thread.
