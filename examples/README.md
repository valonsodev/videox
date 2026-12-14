# Desktop players

These examples use the local videox crates with `wgpu` 30. Their [Cargo workspace](Cargo.toml) has its own lockfile. Cargo fetches zgui from GitHub automatically.

| Player | What to look for |
| --- | --- |
| [egui](egui-player/src/main.rs) | Texture registration, playback controls, track selection and Wayland presentation feedback |
| [zgui](zgui-player/src/main.rs) | Shared textures, event-driven redraws and [seek previews](zgui-player/src/preview.rs) |
| [HDR](hdr-player/src/main.rs) | BT.2100 PQ surface negotiation and SDR fallback |

Install the [native dependencies](../docs/build.md) and run these commands from the **repository root**. The first command generates test media. You can skip it if you supply your own file or HTTP(S) URL after `--`.

```sh
cargo xtask fixtures
cargo run --locked --manifest-path examples/Cargo.toml -p egui-player
cargo run --locked --manifest-path examples/Cargo.toml -p zgui-player
cargo run --locked --manifest-path examples/Cargo.toml -p hdr-player -- fixtures/hdr.mkv
```

The egui player provides playback controls, a seek bar and a track menu. The zgui example presents the imported texture directly through a `SurfaceHandle`. It sizes video and ASS to the content box and wakes on decoder events and player deadlines. It uses the surface refresh prediction and associates the latest reported presentation time with the most recent submitted frame. This association is approximate if the compositor skips a commit. The HDR example requests a BT.2100 PQ surface where supported and otherwise uses SDR.

Set `VIDEO_SOFTWARE=1` for CPU decoding and upload, `VIDEO_MUTE=1` to keep audio timing at zero volume, and `VIDEO_EXIT=1` for automatic exit at EOF. Set `VIDEO_TRACE=1` on egui to print Wayland presentation measurements. The player itself never owns the surface or the event loop.

## Seek previews in zgui

Move over the timeline or drag the playhead to see a thumbnail, time and chapter. Hovering leaves playback alone. Dragging keeps the player's existing live scrubbing behavior. The preview worker warms up in the background for seekable videos with a known duration. It requests a fast image while the pointer moves and an accurate image from the original video after 250 ms at rest.

A second zgui `SurfaceHandle` shares the player's graphics device and queue. With supported hardware decoding, the original video's decoded pixels stay on the GPU. The host imports textures on the UI thread and retains up to 32 keyed previews. A source, video track or device change resets the cache. Software fallback uploads small RGBA images.

For a local SDR file such as `movie.mkv`, the example automatically looks for `movie-previews.mkv` alongside it. The optional MJPEG file trades a small CPU decode and texture upload for faster previews. Generate it once from the matching video. A missing or unreadable preview file falls back to the original video. Network sources use the original URL.

```sh
cargo xtask thumbnail-track movie.mkv movie-previews.mkv
cargo run --locked --release --manifest-path examples/Cargo.toml -p zgui-player -- movie.mkv
```

The preview tests use zgui's simulated clock and wgpu's in-memory test backend.

```sh
cargo xtask fixtures --size 640x360
cargo test --locked --manifest-path examples/Cargo.toml --workspace -- --include-ignored
```

## Validate on Linux

Run `examples/check-linux.sh` after generating the fixtures with `cargo xtask fixtures`. This requires Wayland with presentation feedback, XWayland, hardware Main 10 decoding and the Khronos validation layer. It checks all three hosts, including the forced SDR software path, and saves logs in `examples/target/`. The script expects all 144 video frames or all 24 HDR frames to reach the player on a machine capable of real-time playback.
