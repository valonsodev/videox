# Integrate a wgpu host

When your application and this checkout share a parent directory, use path dependencies. For Git dependencies, see the [README](../README.md).

```toml
[dependencies]
wgpu-video = { path = "../wgpu-video/crates/player" }
wgpu-video-wgpu = { path = "../wgpu-video/crates/wgpu", features = ["wgpu31"] }
anyhow = "1"
```

## Create the device

For `wgpu` 30, change `wgpu31` to `wgpu30` in both `Cargo.toml` and the `use` statement. Both features are additive and can be enabled together when a workspace contains both `wgpu` versions.

Call `Output::negotiate` before your UI framework creates its renderer, then pass `output.device()` and `output.queue()` into the framework. A host that already owns a `wgpu::Device` and `wgpu::Queue` can always call `Output::attach` for CPU RGBA uploads. On Windows DX12 and macOS Metal, an existing host can also call `Output::try_attach` to attach native GPU decoding to its own device.

```rust
use wgpu_video::Player;
use wgpu_video_wgpu::wgpu31 as bridge;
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

Opening and probing a source runs synchronously. Move `Player::builder(...).open()` to a loader thread when opening network streams. The `wake` callback runs on worker threads and should enqueue a redraw and return without blocking.

## Drive the event loop

1. On resize, call `player.set_output_size(Some((width, height)))?` with the physical video content box in `1..=16384`, excluding letterboxing. Pass `None` to return to source resolution. The renderer scales the coded frame and rasterizes ASS subtitles at that size. Already queued frames keep their earlier dimensions.
2. On redraw, call `player.prepare_frame(timing)`. Pass a `PresentationTiming` with your host refresh interval and predicted presentation `Instant` when available. All host instants use Rust's monotonic `Instant`.
3. When `prepare_frame` returns `Some((id, lease))`, call `output.texture(lease)?` and sample its view, or draw it with `bridge::Blitter`. Keep displaying your last texture when `prepare_frame` returns `None`. Release old textures and bind groups once replaced so GPU slots can return to the decoder's pool.
4. Pair `id` with the surface commit that first displays the frame, then call `player.report_presented(Feedback { id, presented })` with actual presentation time in the same monotonic clock domain. Omit `report_presented` when your platform has no presentation feedback so the predictor uses host estimates.
5. Schedule your next redraw at `player.next_deadline(timing)` and drain `player.event()` on every update. Handle `Event::Error`, `Event::Warning`, `Event::DecodePath`, `Event::QualityChanged`, and `Event::Ended`. Keep driving GPU retirement through regular submissions or `device.poll(...)` so finished textures return to the pool.

## Orientation and aspect ratio

Normal playback delivers frames in coded orientation. Read `Track::rotation` (0, 90, 180, or 270 degrees) and `Track::display_aspect()` from `player.info()` for the active video track, then apply rotation and aspect ratio in your host layout or shader. `bridge::Blitter` copies the frame straight into a render target with linear sampling and does not rotate.

Seek previews from `wgpu_video::thumbnail` behave differently. They bake stream rotation into the output image across every backend so preview widgets can display them upright without extra transforms.

## GPU ownership, slot reuse, and fallbacks

`Output::negotiate` on Linux Vulkan selects a Vulkan 1.3+ graphics and compute family, prefers two queues, and falls back to a shared queue when `VK_KHR_internally_synchronized_queues` is available. When required synchronization is unavailable, negotiation returns an error and the host falls back to `request_device` and `Output::attach`.

Hardware decoding avoids host pixel copies (`DecodePath::Hardware`) only when the negotiated device, driver, codec, and surface interop support direct GPU transfer. If hardware decoding or GPU rendering fails for a stream or frame, the player falls back to GPU upload (`DecodePath::SoftwareGpu`), hardware download (`DecodePath::HardwareDownload`), or CPU RGBA (`DecodePath::Software`), updating `Event::DecodePath`. A warning can accompany a fallback.

Each GPU video decoder keeps a bounded LIFO pool of up to 8 retired slots keyed by `(width, height, SDR or HDR)`. Dropping a `wgpu::Texture` or `FrameLease` returns compatible slots once GPU reads finish, and incompatible slots after a resize or SDR/HDR change are freed outside the pool lock. On Windows with `wgpu30`, `wgpu-hal` has no texture retirement callback, so the bridge disables reuse on each imported frame and allocates a fresh shared texture per frame.

## Native rendering without wgpu

`Player::open` works without `wgpu-video-wgpu` and delivers packed `Pixels::Rgba` bytes. For a custom GPU host using `wgpu-video-native` directly, keep every `GpuFrame` alive until the last GPU read completes. On Vulkan, wait on `GpuFrame::ready()` before sampling and leave the image in `SHADER_READ_ONLY_OPTIMAL`. `Device` keeps its host owner alive until after native teardown finishes. When replacing a Vulkan swapchain directly, call the unsafe `Device::wait_idle` while holding exclusive access to the host queue so `vkDeviceWaitIdle` serializes with native media submissions. The `wgpu-video-wgpu` bridge handles these synchronization and lifetime rules for `wgpu` 30 and 31.
