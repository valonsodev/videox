# Desktop players

The players use `wgpu` 30 and the local videox crates. The [examples workspace](Cargo.toml) has its own lockfile. Cargo fetches zgui from GitHub.

| Player | What to look for |
| --- | --- |
| [egui](egui-player/src/main.rs) | Texture registration, playback controls, track selection and Wayland presentation feedback |
| [zgui](zgui-player/src/main.rs) | Shared textures, event-driven redraws and [seek previews](zgui-player/src/preview.rs) |
| [HDR](hdr-player/src/main.rs) | BT.2100 PQ surface negotiation and SDR fallback |

Install the [native dependencies](../docs/build.md) and run the commands from the repository root. Skip `cargo xtask fixtures` if you pass your own file or HTTP(S) URL after `--`.

```sh
cargo xtask fixtures
cargo run --locked --manifest-path examples/Cargo.toml -p egui-player
cargo run --locked --manifest-path examples/Cargo.toml -p zgui-player
cargo run --locked --manifest-path examples/Cargo.toml -p hdr-player -- fixtures/hdr.mkv
```

The zgui player draws video and ASS subtitles at the size of the content area. It uses the surface refresh prediction to schedule redraws. If the compositor skips a commit, the reported presentation time may refer to a different frame.

| Variable | Effect |
| --- | --- |
| `VIDEO_SOFTWARE=1` | Decode on the CPU and upload frames to the GPU |
| `VIDEO_MUTE=1` | Mute audio while keeping the audio clock running |
| `VIDEO_EXIT=1` | Exit at the end of playback |
| `VIDEO_TRACE=1` | Print Wayland presentation measurements in the egui player |

## Seek previews in zgui

Hover over the timeline to see a thumbnail, time, and chapter without seeking. Drag the playhead to scrub. For seekable videos with a known duration, the player warms up the preview worker in the background. It requests a fast preview while the pointer moves and an accurate frame from the original video after 250 ms at rest.

A second zgui `SurfaceHandle` shares the player's graphics device and queue. The UI thread imports GPU textures directly or uploads small RGBA images after software decoding. It caches up to 32 previews and clears them when the source, video track, or device changes.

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
