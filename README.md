# videox

`videox` plays local files, HTTP streams, and HLS in a Rust app. You control the window and render loop. The player handles audio, subtitles, and frame timing.

Draw frames as `wgpu` textures or read the RGBA pixels directly. The [thumbnail decoder](docs/thumbnails.md) generates seek previews without moving the playhead.

## Run a player

Install the [native dependencies](docs/build.md), then run the egui player from the repository root with a file or URL.

```sh
cargo run --locked --manifest-path examples/Cargo.toml -p egui-player -- movie.mkv
```

The [desktop examples](examples/README.md) also include a zgui player with seek previews and an HDR player.

## Add it to your app

Use `videox` on its own for CPU frames. For `wgpu` textures, add `videox-wgpu` and enable the feature that matches your renderer, `wgpu30` or `wgpu31`.

```toml
[dependencies]
anyhow = "1"
videox = { git = "https://github.com/valonsodev/videox.git" }
videox-wgpu = { git = "https://github.com/valonsodev/videox.git", features = ["wgpu31"] }
```

```rust
use videox::Player;

fn start(path: &str) -> anyhow::Result<Player> {
    let mut player = Player::open(path)?;
    player.play();
    Ok(player)
}
```

`Player::open` starts with CPU output and audio enabled. It blocks while FFmpeg probes the source, so open network streams on a worker thread.

On redraw, call `player.prepare_frame(timing)`. Keep the previous frame if it returns `None`. Drain `player.event()` to handle errors and playback changes.

For GPU playback, [create a shared device](docs/integration.md) before opening the player. The [playback guide](docs/playback.md) covers seeking, track selection, subtitles, and HDR.

## GPU backends

| Platform | Decoding | Rendering |
| --- | --- | --- |
| Linux | NVDEC on NVIDIA, Vulkan Video or VA-API on other adapters | Vulkan 1.3+ with `libplacebo` |
| Windows | D3D11VA | `libplacebo` on D3D11, shared with Direct3D 12 |
| macOS | VideoToolbox | Core Image on Metal |

On Linux, Vulkan needs two queues in the same graphics and compute family or one queue with `VK_KHR_internally_synchronized_queues`. If your device can't share textures, [upload CPU frames](docs/integration.md#create-the-device) instead.

## Try it without a window

The [thumbnail example](crates/player/examples/thumbnails.rs) builds a six-frame filmstrip and prints preview timestamps. Run it from the repository root with generated media.

```sh
cargo xtask fixtures --size 640x360
cargo run --locked -p videox --example thumbnails -- fixtures/thumbnail.mp4
```

## Crates

| Crate | Use it for |
| --- | --- |
| [`videox`](crates/player/README.md) | Playback, audio, subtitles, and thumbnails |
| [`videox-wgpu`](crates/wgpu/README.md) | Importing and drawing video textures in `wgpu` 30 or 31 |
| [`videox-native`](crates/native/README.md) | Reading packets and decoding frames directly with FFmpeg |
| [`videox-core`](crates/core/README.md) | Frame timing and adaptive bitrate selection without native dependencies |

[Upgrading from `wgpu-video`](docs/migration.md)

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
