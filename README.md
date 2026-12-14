# wgpu-video

Play video inside a Rust application that already owns its window and render loop. On redraw, call `Player::prepare_frame` to get the frame due at the next refresh. You can draw it alongside your UI or work with RGBA bytes directly.

The player uses FFmpeg for decoding, CPAL for audio and libass for styled subtitles. It supports local files, HTTP and HLS. A separate [thumbnail decoder](docs/thumbnails.md) lets you preview a seek without moving the playhead.

This is an experimental library. Linux on NVIDIA has had the most testing. See the [playback and thumbnail measurements](benchmarks/README.md) for timings and test conditions.

## Add it to your app

Install the [native dependencies](docs/build.md) first. Use the bridge that matches your wgpu version. For wgpu 30, change the package name to `wgpu-video-wgpu30`. You can omit the bridge entirely for CPU output.

```toml
[dependencies]
anyhow = "1"
wgpu-video = { git = "https://github.com/valonsodev/wgpu-video.git" }
bridge = { package = "wgpu-video-wgpu31", git = "https://github.com/valonsodev/wgpu-video.git" }
```

```rust
use wgpu_video::Player;

fn start(path: &str) -> anyhow::Result<Player> {
    let mut player = Player::open(path)?;
    player.play();
    Ok(player)
}
```

This example starts playback with software output. Call `prepare_frame` on redraw to receive frames and drain `event()` for errors.

Opening a source can block while FFmpeg probes it. For network streams, open it on a loader thread. To import textures, [set up the device and redraw callback](docs/integration.md) before starting playback.

## Try it without a window

From the repository root, generate a four-second clip and run the [thumbnail example](crates/player/examples/thumbnails.rs). It builds a six-position filmstrip and prints the timestamps of fast and accurate previews.

```sh
scripts/thumbnails.sh
cargo run --locked -p wgpu-video --example thumbnails -- fixtures/thumbnail.mp4
```

For playback controls, frame timing and streaming, see the [playback guide](docs/playback.md). The [build guide](docs/build.md) covers the test suite and GPU probes for both wgpu versions.

## Platform support

| Host | Accelerated implementation | Verification |
| --- | --- | --- |
| Linux, Wayland and X11 | Vulkan 1.3 with separate queues or an internally synchronized shared queue. NVDEC matches the Vulkan UUID on NVIDIA. Other drivers can use Vulkan Video or VA-API on the corresponding DRM render node. libplacebo renders into sampled images. | Both queue modes tested on NVIDIA with wgpu 30 and 31. Wayland and XWayland tested. Other vendors need hardware validation. |
| Windows | D3D11VA decode, libplacebo D3D11 render, shared DX12 texture and fence on the host adapter. wgpu 31 recycles textures on retirement. wgpu 30 requires a fresh allocation per frame. | Both probes cross-linked for x86-64 Windows with MSYS2 libraries. DX12 runtime tests are pending. |
| macOS | VideoToolbox IOSurface, Core Image and Metal on the host device | Rust type-checked for Apple Silicon. The Objective-C shim needs a native build and runtime tests. |

`WGPU_VIDEO_QUEUE=shared` forces the single-queue path for validation. Negotiation fails safely when required synchronization is unavailable. Use the upload fallback in the [integration guide](docs/integration.md) in that case.

## Workspace

| Crate | Responsibility |
| --- | --- |
| `wgpu-video` | Player, demux and decode workers, CPAL playback, seeking and track changes |
| `wgpu-video-core` | Presentation predictor and adaptive quality policy, with no external dependencies |
| `wgpu-video-native` | FFmpeg, libass and the platform GPU implementation behind an ownership boundary |
| `wgpu-video-gpu` | Re-exports native device, pixel and frame lease types |
| `wgpu-video-wgpu30`, `wgpu-video-wgpu31` | Optional host device negotiation, texture import and blit |

Both bridges share source in `crates/bridge`. Use Git or a local checkout so Cargo can find that directory.

## License

Choose [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). Check the licenses and build options of the native dependencies before distributing binaries. The fixture encoders only run in the test scripts.
