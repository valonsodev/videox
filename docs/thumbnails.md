# Seek-bar thumbnails

Use `wgpu_video::thumbnail` to preview a seekable file, HTTP resource or HLS VOD without moving the playhead. Creating a player starts no thumbnail work. `player.thumbnail_decoder()` takes a snapshot of the current video ID, native device and HTTP headers. It prefers hardware decoding on that device and supports software fallback. Create a new decoder after changing tracks or devices.

```rust
use std::time::Duration;
use wgpu_video::thumbnail::{Precision, Size, ThumbnailRequest};

// Once, on a loader thread. The first render can initialize GPU pipelines.
let mut decoder = player.thumbnail_decoder();
decoder.prewarm(Duration::ZERO, Size::default())?;
let mut previews = decoder.into_worker(wake)?;

// On pointer movement. The UI never waits for a seek.
let request = ThumbnailRequest {
    position: Duration::from_millis(42_500),
    ..Default::default()
};
let id = previews.request(request)?;

// On redraw. Retain the previous texture if nothing is ready.
if let Some(done) = previews.poll().filter(|done| done.id == id) {
    let frame = done.result?;
    let actual_us = frame.pts;
    let texture = output.texture(frame)?;
    // Store the texture in your UI state.
}

// Optional, once the pointer settles.
let id = previews.request(ThumbnailRequest { precision: Precision::Accurate, ..request })?;

// On pointer leave, hide the preview and invalidate unfinished work.
previews.cancel();
```

For lazy startup, omit `prewarm`. To warm up without a loader thread, send an initial `request` to the worker before the first hover and use the returned image. `open()` alone probes the original source without rendering. For standalone use, construct `ThumbnailDecoder::new(url, options)` and pass `ThumbnailOptions { device: output.native(), ..Default::default() }` to use the bridge's native device. With no device the output is packed SDR RGBA8. Software decoding defaults to four slice threads for parallel work within one picture. Set `threads: 1` to limit CPU use. Codec and bitstream support determine the speedup.

## Pregenerated previews

For frequent scrubbing, supply a small seekable video whose timeline matches the original. The helper below makes a Matroska file of independent JPEG pictures from the first video's keyframes. It fits the images inside 240 × 135, preserves variable keyframe spacing and refuses to overwrite an existing file. Use an SDR source for this helper.

```sh
scripts/thumbnail-track.sh movie.mkv movie-previews.mkv
cargo run -p wgpu-video --example thumbnails -- movie.mkv movie-previews.mkv
```

```rust
let decoder = player.thumbnail_decoder()
    .with_preview_track("movie-previews.mkv", Default::default());
let mut previews = decoder.into_worker(wake)?;
```

`Fast` now reads only the preview input. `Accurate` uses the original video. Both open independently on demand, so a failed preview returns an error without fetching the original. For an embedded preview stream, pass the movie URL and `ThumbnailOptions { video: Some(preview_id), ..Default::default() }` to `with_preview_track`. Preview headers and device are configured separately. Supplying another URL never forwards the original's credentials. A remote preview uses additional bandwidth.

## Reusing pictures and caching

Fast requests landing on the same identifiable key packet automatically reuse the last decoded picture, including across output sizes. Each call still produces an independent frame lease. To skip rendering as well, call `prepare` on a loader thread, check `prepared.key()` against a host cache, and call `prepared.render()` only on a miss. Preparation can seek and read a compressed packet. Rendering resumes from that packet. The [headless example](../crates/player/examples/thumbnails.rs) shares a bounded cache between a filmstrip and an interactive worker via `prepare_with_cancel`.

A `ThumbnailKey` includes the stream ID, packet PTS, file offset and resolved dimensions. Scope the cache to the source version, preview track and device. Accurate requests and packets lacking a reliable key return `None` and should be rendered normally. Cache CPU images, imported textures or atlas entries in the host. A 240 × 135 RGBA image uses 129,600 bytes before texture or allocator overhead. Bound retained textures to allow GPU slots to recycle.

## Scheduling

One worker runs one provider call and keeps one replaceable pending position and one unread result. Fast requests finish during continuous dragging. A new position cancels outdated accurate work. Identical pending or active requests reuse their ID. IDs can be skipped. The wake callback runs outside the worker lock and can race cancellation, so always check `poll()`. Call `player.seek()` separately when the user commits.

## Precision

`Fast` returns the first decodable picture from a backward seek. Keyframe spacing can put it seconds from the pointer. `Accurate` decodes through the requested time and uses the next presentation timestamp to resolve variable frame durations. It returns the first or last available picture outside the video interval. Positions use `Duration` and the actual frame PTS uses microseconds.

## Sizing

The default `Size::Fit(240, 135)` preserves display aspect ratio without padding. `Size::Exact(w, h)` stretches to the requested dimensions. `Size::Original` corrects the selected input's dimensions for non-square pixels and rotation. Dimensions are physical pixels in 1..=16384. Thumbnails exclude audio and subtitles.

## Prefetch

Run `decoder.extract(request)?` on your own thread in the order you want. Nearby accurate requests can share decoded pictures. `stats()` combines seeks, received pictures, renders and keyframe reuse across both inputs.

## Custom sources

`ThumbnailWorker::with_provider(wake, move |request, cancel| { ... })` accepts a stateful provider returning `anyhow::Result<T>` for any `Send + 'static` output. Return a sprite-sheet index, shared image or remote preview for sources that cannot seek. Check `cancel.is_cancelled()` between expensive steps, or call `decoder.extract_with_cancel(request, cancel)` inside a wrapper. Dropping the worker signals shutdown without waiting for a running provider.

See [thumbnail measurements](../benchmarks/README.md#seek-bar-thumbnails) for latency, CPU and memory costs.
