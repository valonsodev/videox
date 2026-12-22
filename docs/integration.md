# Integrate a wgpu host

When your application and this checkout share a parent directory, use path dependencies. For Git dependencies, see the [README](../README.md).

```toml
[dependencies]
videox = { path = "../videox/crates/player" }
videox-wgpu = { path = "../videox/crates/wgpu", features = ["wgpu31"] }
anyhow = "1"
```

## Create the device

For `wgpu` 30, change `wgpu31` to `wgpu30` in both `Cargo.toml` and the `use` statement. Both features are additive and can be enabled together when a workspace contains both `wgpu` versions.

Call `Output::negotiate` before your UI framework creates its renderer. Pass `output.device()` and `output.queue()` to the framework.

If you already have a `wgpu::Device` and `wgpu::Queue`, use `Output::attach` to upload CPU frames. On Windows (DX12) and macOS (Metal), you can also use `Output::try_attach` for hardware decoding on your existing device.

```rust
use videox::Player;
use videox_wgpu::wgpu31 as bridge;
use bridge::{Output, wgpu};

async fn open(
    adapter: &wgpu::Adapter,
    url: &str,
    wake: impl Fn() + Send + Sync + 'static,
) -> anyhow::Result<(Output, Player)> {
    let desc = wgpu::DeviceDescriptor::default();
    let output = match Output::negotiate(adapter, &desc) {
        Ok(shared) => shared,
        Err(_) => {
            let (device, queue) = adapter.request_device(&desc).await?;
            Output::attach(&device, &queue)
        }
    };
    let mut player = Player::builder(url)
        .device(output.native())
        .wake(wake)
        .open()?;
    player.play();
    Ok((output, player))
}
```

`Player::builder(...).open()` blocks while FFmpeg probes the source. Open network streams on a loader thread. The `wake` callback runs on worker threads, so queue a redraw and return immediately.

## Drive the event loop

1. On resize, pass the video area in physical pixels to `player.set_output_size(Some((width, height)))?`. Exclude letterboxing. Each dimension must be in `1..=16384`. Pass `None` for source resolution. The change applies to new frames and their subtitles. Queued frames keep their old size. A paused picture is drawn again at the new size.
2. On redraw, call `player.prepare_frame(timing)`. Include the refresh interval and predicted presentation `Instant` in `PresentationTiming` when available.
3. For `Some((id, frame))`, call `output.texture(frame)?`. Sample the texture view or draw it with `bridge::Blitter`. For `None`, keep displaying the last texture.
4. If the platform reports presentation times, pair `id` with the first surface commit that displays the frame. Call `player.report_presented(Feedback { id, presented })` with the actual time on the same monotonic clock as the prediction. Otherwise, skip this step.
5. Schedule the next redraw at `player.next_deadline(timing)`. Drain `player.event()` on every update to handle errors, warnings, changes in quality or decode path, and the end of playback.

## Orientation and aspect ratio

For playback, look up the active track with `player.info().video_track(player.selection().video)`. Its `format` has the `rotation` (0, 90, 180, or 270 degrees) and `display_aspect()` to apply in your layout or shader. `bridge::Blitter` uses linear sampling and leaves the frame in its original orientation.

Thumbnails already include rotation. Draw them as returned.

## GPU ownership, slot reuse, and fallbacks

On Linux, `Output::negotiate` needs Vulkan 1.3 or later. It prefers two queues in the same graphics and compute family. A single queue requires `VK_KHR_internally_synchronized_queues`. If negotiation fails, use `request_device` and `Output::attach` as shown above.

A stream can switch between hardware and software decoding during playback. Watch `Event::DecodePath` to see [where frames are decoded and converted](playback.md#diagnostics-and-fallbacks).

Drop old textures, bind groups, and frames when you replace them. Submit work regularly or call `device.poll(...)` so the decoder can reuse textures after GPU reads finish. Each decoder keeps up to eight slots for matching dimensions and SDR or HDR format. On Windows, `wgpu30` lacks a texture retirement callback, so each frame gets a fresh shared texture.

## Native rendering without wgpu

`Player::open` returns a player that delivers packed `Pixels::Rgba` bytes without `videox-wgpu`.

If you use `videox-native` directly, keep each `GpuFrame` alive until the last GPU read finishes. `Device` keeps the host owner alive through teardown.

On Vulkan, wait on `GpuFrame::ready()` before sampling and leave the image in `SHADER_READ_ONLY_OPTIMAL`. When replacing a swapchain, hold exclusive access to the host queue and call the unsafe `Device::wait_idle` to serialize `vkDeviceWaitIdle` with media submissions. The `videox-wgpu` bridge handles synchronization for `wgpu` 30 and 31.
