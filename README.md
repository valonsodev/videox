# wgpu-video

Windowless playback for Rust applications. The host chooses the graphics adapter, owns the event loop, composites the video and presents its surface. The player decodes ahead and returns a lease for the frame due at the next visible refresh.

This is an experimental workspace. Linux on NVIDIA has been exercised end to end. See [measurements and limitations](benchmarks/README.md) for the actual test conditions.

| Crate | Responsibility |
| --- | --- |
| `wgpu-video` | Player, demux and decode workers, CPAL playback, seeking and track changes |
| `wgpu-video-core` | Presentation predictor and adaptive quality policy, with no external dependencies |
| `wgpu-video-native` | FFmpeg, libass and the platform GPU implementation behind an ownership boundary |
| `wgpu-video-gpu` | Re-exports native device, pixel and frame lease types |
| `wgpu-video-wgpu30`, `wgpu-video-wgpu31` | Optional host device negotiation, texture import and blit |

The player has no GUI or wgpu dependency. Pick the bridge matching the application's wgpu major version. The bridges share source in `crates/bridge` and are intended for workspace or git consumption. The egui, zgui and HDR hosts live in the separate sibling checkout `../wgpu-video-examples`.

## Build and test

Use recent stable Rust, a C11 compiler and pkg-config. The tested Linux setup used FFmpeg 9.1, libass 0.17.5, libplacebo 7.387 with Vulkan, Vulkan 1.4.363 headers and loader, and ALSA development files. FFmpeg needs avformat, avcodec, avutil, avfilter, swresample and swscale. Enable zscale and tonemap for software HDR conversion. Codec, hardware and network protocol support depend on the FFmpeg build. On Windows use the Windows SDK and a D3D11-enabled libplacebo build. On macOS use Xcode with Metal and Core Image. All native library search paths go through pkg-config.

Linux builds use the queue flag fields in FFmpeg and libplacebo and need Vulkan headers that define `VK_KHR_internally_synchronized_queues`. This extension is optional at runtime when the driver has two graphics queues and FFmpeg exposes its queue lock callbacks.

The fixture scripts also use Bash, fontconfig, DejaVu Sans and FFmpeg CLI builds with libx264 and libx265. No media downloads are needed.

```sh
cargo build --workspace
scripts/fixture.sh
scripts/hdr.sh
scripts/hls.sh
cargo test --workspace -- --include-ignored
python3 scripts/network.py
# Linux, with AddressSanitizer and UndefinedBehaviorSanitizer
scripts/native-test.sh
# With an active audio device, simulate output loss and verify recovery
VIDEO_TEST_AUDIO=1 cargo test -p wgpu-video recover_audio_device -- --ignored
```

The following hardware probes deliberately fail on fallback. They import the frames, keep an older texture alive through subsequent decode work, and compute a small aggregate in a shader.

```sh
cargo run -p wgpu-video-wgpu30 --example probe30 -- fixtures/main10.mkv
cargo run -p wgpu-video-wgpu31 --example probe31 -- fixtures/main10.mkv
VIDEO_HDR=1 cargo run -p wgpu-video-wgpu31 --example probe31 -- fixtures/hdr.mkv
```

## Integrate a host

For a local checkout, select one version in the application manifest.

```toml
[dependencies]
wgpu-video = { path = "../wgpu-video/crates/player" }
bridge = { package = "wgpu-video-wgpu31", path = "../wgpu-video/crates/wgpu31" }
anyhow = "1"
```

Negotiate before the framework creates its renderer. Use the resulting device **and** queue for the host. A framework with an existing device can always use `Output::attach` for uploads. On DX12 and Metal it can also attempt `Output::try_attach`.

```rust
use bridge::{Output, wgpu};
use std::sync::Arc;
use wgpu_video::{Options, Player};

async fn open(
    adapter: &wgpu::Adapter,
    url: &str,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> anyhow::Result<(Output, Player)> {
    let desc = wgpu::DeviceDescriptor::default();
    let output = match Output::negotiate(adapter, &desc) {
        Ok(shared) => shared,
        Err(_) => {
            let (device, queue) = adapter.request_device(&desc).await?;
            Output::attach(&device, &queue)
        }
    };
    let mut player = Player::with_options(url, Options {
        device: output.native(), wake, ..Default::default()
    })?;
    player.play();
    Ok((output, player))
}
```

Opening and probing a source is synchronous. Run that part on a loader thread when network latency matters. The wake callback can run on a worker thread and should enqueue a redraw without blocking.

1. Optionally call `player.set_output_size(Some((width, height)))?` on resize with the physical video content area, excluding letterboxing. The host chooses the aspect ratio. The renderer scales the video and rasterizes ASS at that size. Pass `None` for source resolution. Queued frames retain their previous dimensions.
2. On redraw call `player.prepare_frame(timing)`. Supply a `PresentationTiming` with a host prediction and refresh interval if available. All host timestamps use Rust's monotonic `Instant`.
3. For `Some((id, lease))`, call `output.texture(lease)?` and sample its view, or use `bridge::Blitter` to draw into your own render attachment. Keep the last view on `None`. Release old bindings when replaced. Holding every past view keeps every corresponding GPU allocation live.
4. Associate the ID with the surface commit that first displays the frame. Call `player.report_presented(Feedback { id, presented })` with actual presentation feedback in the same clock domain. Omit feedback when unavailable. The predictor then uses host estimates. The egui example uses Wayland presentation-time feedback.
5. Schedule a wake at `player.next_deadline(timing)` and drain `player.event()` on every update. Handle errors, warnings, quality switches and end of stream. Keep polling the GPU through normal submissions or device polling so retired textures can return to the pool.

`Player::open` works without a bridge and produces owned RGBA bytes. For a native GPU integration, keep each `GpuFrame` alive through the last GPU read. On Vulkan, wait on `ready()` before sampling and leave the image in shader-read-only layout. The wgpu bridges implement these synchronization and lifetime rules. On Vulkan they also serialize wgpu's device-wide swapchain waits with media queue submissions. If integrating native Vulkan directly, use the device's unsafe `wait_idle` method with exclusive access to the host queue when replacing a swapchain.

## Seek-bar thumbnails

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
if let Some(done) = previews.poll() {
    let frame = done.result?;
    let actual_us = frame.pts;
    let texture = output.texture(frame)?;
    // Compare done.id to id if only the latest request should be displayed.
}

// Optional, once the pointer settles.
previews.request(ThumbnailRequest { precision: Precision::Accurate, ..request })?;

// On pointer leave, hide the preview and invalidate unfinished work.
previews.cancel();
```

For lazy startup, omit `prewarm`. To warm up without a loader thread, send an initial `request` to the worker before the first hover and use the returned image. `open()` alone probes the original source without rendering. For standalone use, construct `ThumbnailDecoder::new(url, options)` and pass `ThumbnailOptions { device: output.native(), ..Default::default() }` to use the bridge's native device. With no device the output is packed SDR RGBA8. Software decoding defaults to four slice threads for parallel work within one picture. Set `threads: 1` to limit CPU use. Codec and bitstream support determine the speedup.

### Pregenerated previews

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

### Reusing pictures and caching

Fast requests landing on the same identifiable key packet automatically reuse the last decoded picture, including across output sizes. Each call still produces an independent frame lease. To skip rendering as well, call `prepare` on a loader thread, check `prepared.key()` against a host cache, and call `prepared.render()` only on a miss. Preparation can seek and read a compressed packet. Rendering resumes from that packet. The [headless example](crates/player/examples/thumbnails.rs) shares a bounded cache between a filmstrip and an interactive worker via `prepare_with_cancel`.

A `ThumbnailKey` includes the stream ID, packet PTS, file offset and resolved dimensions. Scope the cache to the source version, preview track and device. Accurate requests and packets lacking a reliable key return `None` and should be rendered normally. Cache CPU images, imported textures or atlas entries in the host. A 240 × 135 RGBA image uses 129,600 bytes before texture or allocator overhead. Bound retained textures to allow GPU slots to recycle.

- **Scheduling** — One worker runs one provider call and keeps one replaceable pending position and one unread result. Fast requests finish during continuous dragging. A new position cancels outdated accurate work. Identical pending or active requests reuse their ID. IDs can be skipped. The wake callback runs outside the worker lock and can race cancellation, so always check `poll()`. Call `player.seek()` separately when the user commits.
- **Precision** — `Fast` returns the first decodable picture from a backward seek. Keyframe spacing can put it seconds from the pointer. `Accurate` decodes through the requested time and uses the next presentation timestamp to resolve variable frame durations. It returns the first or last available picture outside the video interval. Positions use `Duration` and the actual frame PTS uses microseconds.
- **Sizing** — The default `Size::Fit(240, 135)` preserves display aspect ratio without padding. `Size::Exact(w, h)` stretches to the requested dimensions. `Size::Original` corrects the selected input's dimensions for non-square pixels and rotation. Dimensions are physical pixels in 1..=16384. Thumbnails exclude audio and subtitles.
- **Prefetch** — Run `decoder.extract(request)?` on your own thread in the order you want. Nearby accurate requests can share decoded pictures. `stats()` combines seeks, received pictures, renders and keyframe reuse across both inputs.
- **Custom sources** — `ThumbnailWorker::with_provider(wake, move |request, cancel| { ... })` accepts a stateful provider returning `anyhow::Result<T>` for any `Send + 'static` output. Return a sprite-sheet index, shared image or remote preview for sources that cannot seek. Check `cancel.is_cancelled()` between expensive steps, or call `decoder.extract_with_cancel(request, cancel)` inside a wrapper. Dropping the worker signals shutdown without waiting for a running provider.

See [thumbnail measurements](benchmarks/README.md#seek-bar-thumbnails) for latency, CPU and memory costs.

## Playback behavior

- `play`, `pause`, `seek`, `position`, `set_volume` and `chapter` control playback. Seek positions use `Duration`. Frame timestamps, chapter start times and subtitle delay use microseconds. The playback clock follows CPAL's predicted audio playback timestamp and falls back to monotonic time if audio is unavailable. If CPAL reports a failed device, the player retries the default output in the background. Recovery can rebuffer. The resampler follows changes to the decoded sample format, rate and channel layout.
- Use `info().tracks` and `select` for video, audio and subtitles. A track ID of -1 disables audio or subtitles. Embedded fonts are passed to libass. `set_subtitle_delay` takes effect on subsequent renders and leaves already queued frames intact. Replacing a subtitle track or file reconfigures the decoder. `external_subtitles` accepts a local file up to 32 MiB. The native decoder also accepts bitmap subtitles. When seeking within a local Matroska file, the player scans up to 30 seconds of preceding packets to recover active dialogue. It stops at 64 MiB or 8,192 packets. Cues outside that window can be missed.
- HTTP(S) and HLS use FFmpeg. `variants()` lists advertised bitrates. Choose `Quality::Track(id)` or leave the default `Quality::Auto`. Automatic selection uses bytes and time spent reading between keyframes, buffered duration and upgrade hysteresis. Seekable inputs restart at the current position when changing tracks. For a live switch the player continues decoding the current playlist until a keyframe arrives on the requested variant, then drains buffered video before replacing the decoders. This can delay the switch. Live windows and unaligned playlists can still cause discontinuities. Ordinary HTTP files need seek support from the server even when the duration is known.
- Replacing the output discards textures tied to the old device. For non-seekable inputs, the player retains references to up to 1,024 compressed packets with a 32 MiB payload limit. The replacement decoder replays from a retained keyframe and skips frames preceding the playhead. If the required keyframe has already been evicted, playback can jump to the next available one.
- SDR textures use sRGB-encoded RGBA8 UNORM. Request `Options::hdr` only with a BT.2100 PQ presentation path. GPU output then uses PQ-encoded RGBA16F. If a frame falls back to software RGBA, switch the target to SDR. The HDR host demonstrates this transition. The caller owns display configuration.
- If frame and refresh periods differ by at most 1 ms, the scheduler chooses the nearest frame and uses up to 1.5 ms of hysteresis around the midpoint. This can display a frame slightly early. For other rates it selects the latest frame due at the predicted display time.
- `stats()` reports the decoder, path, clock, frame drops, transfers and timing. `skipped_before_render` counts late frames skipped before color conversion and composition and is included in `dropped`. The workers skip isolated FFmpeg invalid-data errors and escalate after 16 consecutive failures. Hardware decode can still require a download on an incompatible device. Software decoding can feed either the GPU renderer or the RGBA path. Supply a replacement device through `set_output` after rebuilding a lost host device. Missing codecs, corrupt inputs and failed network reads can still report errors.

## Platform paths

| Host | Accelerated implementation | Verification |
| --- | --- | --- |
| Linux, Wayland and X11 | Vulkan 1.3 with separate queues or an internally synchronized shared queue. NVDEC matches the Vulkan UUID on NVIDIA. Other drivers can use Vulkan Video or VA-API on the corresponding DRM render node. libplacebo renders into sampled images. | Both queue modes tested on NVIDIA with wgpu 30 and 31. Wayland and XWayland tested. Other vendors need hardware validation. |
| Windows | D3D11VA decode, libplacebo D3D11 render, shared DX12 texture and fence on the host adapter. wgpu 31 recycles textures on retirement. wgpu 30 requires a fresh allocation per frame. | Both probes cross-linked for x86-64 Windows with MSYS2 libraries. DX12 runtime tests are pending. |
| macOS | VideoToolbox IOSurface, Core Image and Metal on the host device | Rust type-checked for Apple Silicon. The Objective-C shim needs a native build and runtime tests. |

`WGPU_VIDEO_QUEUE=shared` forces the single-queue path for validation. Negotiation fails safely when required synchronization is unavailable. Use the upload fallback shown above in that case.

Compressed queues use byte, duration and packet limits. The demuxer can read farther ahead when one track is starved, up to 8 seconds for seekable media or 3 seconds for live sources, subject to a 32 MiB threshold and 512 packets per queue. Four decoded frames can wait in the player channel. Seeks replace pending work and invalidate old audio and frame queues. A host may retain an older imported texture during this transition.

The Rust and native source in this workspace is licensed under MIT or Apache-2.0. Check the licenses and build options of the native dependencies separately before distributing binaries. The fixture encoders are only used by test scripts.
