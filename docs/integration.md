# Integrate a wgpu host

If your app and this checkout share a parent directory, use path dependencies. For Git dependencies, see the [README](../README.md).

```toml
[dependencies]
wgpu-video = { path = "../wgpu-video/crates/player" }
wgpu-video-wgpu = { path = "../wgpu-video/crates/wgpu", features = ["wgpu31"] }
anyhow = "1"
```

## Create the device

For wgpu 30, replace `wgpu31` with `wgpu30` in the manifest and import.

Call `Output::negotiate` before the framework creates its renderer. Use the returned device and queue together. A framework with an existing device can always use `Output::attach` for uploads. On DX12 and Metal it can also attempt `Output::try_attach`.

```rust
use wgpu_video_wgpu::wgpu31 as bridge;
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

## Drive the event loop

1. Optionally call `player.set_output_size(Some((width, height)))?` on resize with the physical video content area, excluding letterboxing. The host chooses the aspect ratio. The renderer scales the video and rasterizes ASS at that size. Pass `None` for source resolution. Queued frames retain their previous dimensions.
2. On redraw call `player.prepare_frame(timing)`. Supply a `PresentationTiming` with a host prediction and refresh interval if available. All host timestamps use Rust's monotonic `Instant`.
3. For `Some((id, lease))`, call `output.texture(lease)?` and sample its view, or use `bridge::Blitter` to draw into your own render attachment. Keep the last view on `None`. Release old bindings when replaced. Holding every past view keeps every corresponding GPU allocation live.
4. Associate the ID with the surface commit that first displays the frame. Call `player.report_presented(Feedback { id, presented })` with actual presentation feedback in the same clock domain. Omit feedback when unavailable. The predictor then uses host estimates.
5. Schedule a wake at `player.next_deadline(timing)` and drain `player.event()` on every update. Handle errors, warnings, quality switches and end of stream. Keep polling the GPU through normal submissions or device polling so retired textures can return to the pool.

## Native rendering

`Player::open` works without a bridge and produces owned RGBA bytes. For a native GPU integration, keep each `GpuFrame` alive through the last GPU read. On Vulkan, wait on `ready()` before sampling and leave the image in shader-read-only layout. The wgpu bridges implement these synchronization and lifetime rules. On Vulkan they also serialize wgpu's device-wide swapchain waits with media queue submissions. If integrating native Vulkan directly, use the device's unsafe `wait_idle` method with exclusive access to the host queue when replacing a swapchain.
