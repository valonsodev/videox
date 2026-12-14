# videox

Play video inside a Rust application that owns its window and render loop. On redraw, call `Player::prepare_frame` to get the frame due at the next refresh. Draw it as a `wgpu` texture alongside your UI or work with owned RGBA bytes directly.

The player uses FFmpeg for demuxing and decoding, CPAL for audio output, and `libass` for styled subtitles. It handles local files, HTTP streams, and HLS. A separate [thumbnail decoder](docs/thumbnails.md) generates seek-bar previews without moving the playhead.

This library is experimental. Linux, Windows (MSYS2 UCRT64), and macOS builds, unit tests, and library example compilation pass CI, and the new native Vulkan backend awaits hardware validation. See [platform support](#platform-support-and-testing-status) for details.

## Add it to your app

Install the [native dependencies](docs/build.md) first. Enable the feature in `videox-wgpu` that matches your renderer, `wgpu30` or `wgpu31`. For CPU RGBA output without `wgpu`, depend only on `videox`.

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

This snippet starts playback with software RGBA output and default audio. Call `prepare_frame` on redraw to receive frames and drain `event()` for errors and warnings.

Opening a source blocks while FFmpeg probes it, so move that call to a loader thread for network streams. To import GPU textures, [set up the device and wake callback](docs/integration.md) before starting playback. Upgrading from earlier versions is covered in the [migration guide](docs/migration.md).

## Desktop players

The [examples workspace](examples/README.md) includes an [egui player](examples/egui-player/src/main.rs), a [zgui player with seek previews](examples/zgui-player/src/main.rs), and an [HDR player](examples/hdr-player/src/main.rs). They use this checkout of videox with `wgpu` 30. Run one from the repository root with a local file or URL.

```sh
cargo run --locked --manifest-path examples/Cargo.toml -p egui-player -- movie.mkv
```

## Try it without a window

From the repository root, generate the synthetic test media and run the [thumbnail example](crates/player/examples/thumbnails.rs). It builds a six-position filmstrip and prints the timestamps of fast and accurate previews.

```sh
cargo xtask fixtures --size 640x360
cargo run --locked -p videox --example thumbnails -- fixtures/thumbnail.mp4
```

See the [playback guide](docs/playback.md) for controls, orientation, HDR, error recovery, and streaming. See the [build guide](docs/build.md) for dependencies, environment overrides, tests, and GPU probes.

## Platform support and testing status

| Host | GPU path | Current verification |
| --- | --- | --- |
| Linux (Wayland and X11) | Vulkan 1.3+ with two graphics queues or an internally synchronized shared queue. NVDEC on NVIDIA, Vulkan Video (H.264, HEVC, AV1, VP9) or VA-API on other adapters, rendered through `libplacebo`. | Arch Linux native builds, unit tests, doctests, ASan/UBSan C tests, loopback HTTP/HLS tests, and library example builds pass CI. Before the migration to `ash`, an NVIDIA RTX 3060 Ti (driver 620.85) passed `cargo xtask probe`, `validate --trace`, and `cuda-trace` with `wgpu` 30 and 31. NVDEC playback, HDR, thumbnails, concurrent players, and the shared queue ran with zero host pixel transfers. The new backend needs a repeat of these checks. Vulkan Video and VA-API on other adapters need runtime hardware validation. |
| Windows | D3D11VA decode, `libplacebo` D3D11 render, shared DX12 texture and fence on the host adapter. `wgpu` 31 pools retired textures. `wgpu` 30 allocates a fresh texture per frame. | The Rust backend type-checks for Windows GNU. The migration to `windows` needs native build and DX12 playback validation. |
| macOS | VideoToolbox IOSurface, Core Image, and Metal on the host device. | The Rust backend type-checks for Apple Silicon. The migration to `objc2` needs native build and Metal playback validation. |

Zero host pixel copies (`DecodePath::Hardware`) occur only when the negotiated device, driver, codec, and surface interop support direct GPU transfer. Setting `VIDEOX_QUEUE=shared` forces Linux Vulkan single-queue mode, and `VIDEOX_DECODER=software` forces software decoding. When required synchronization is missing, `Output::negotiate` returns an error so the host can fall back to `request_device` and `Output::attach` for CPU RGBA uploads.

Normal playback delivers coded orientation so the host applies `Track::rotation` and `Track::display_aspect()`. Seek-bar thumbnails bake stream rotation into the rendered pixels on every backend.

## Workspace

| Crate | Scope |
| --- | --- |
| [`videox`](crates/player/README.md) | Player, demux and decode workers, CPAL audio, seeking, track switches, and thumbnails. No UI or `wgpu` dependency. |
| [`videox-core`](crates/core/README.md) | Presentation timing predictor and adaptive bitrate policy with zero external dependencies. |
| [`videox-native`](crates/native/README.md) | FFmpeg, `libass`, `libplacebo`, and platform GPU interop behind an ownership boundary. |
| [`videox-wgpu`](crates/wgpu/README.md) | Optional `wgpu` device negotiation, texture import, and blitter with additive `wgpu30` and `wgpu31` features. |

`videox-wgpu` has no default features. Applications using both `wgpu` 30 and `wgpu` 31 can enable both features and import each version from its own module.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). Review the licenses and build options of your native FFmpeg, `libass`, and `libplacebo` packages before distributing binaries. Fixture encoders run only inside `cargo xtask fixtures`.
