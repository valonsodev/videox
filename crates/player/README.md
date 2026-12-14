# wgpu-video

Play local files, HTTP streams, and HLS inside a Rust application that owns its window and render loop. The player demuxes and decodes with FFmpeg, outputs audio through CPAL, and composites styled subtitles with `libass`. It has no UI framework or `wgpu` dependency and forbids `unsafe` code.

Install the [native dependencies](https://github.com/valonsodev/wgpu-video/blob/main/docs/build.md) before building. Call `Player::open` for CPU RGBA frames or `Player::builder` to pass a native GPU device, HTTP headers, HDR mode, audio toggle, or wake callback.

- [Integrate a wgpu 30 or 31 host](https://github.com/valonsodev/wgpu-video/blob/main/docs/integration.md)
- [Playback controls, tracks, orientation, and fallbacks](https://github.com/valonsodev/wgpu-video/blob/main/docs/playback.md)
- [Generate seek-bar thumbnails](https://github.com/valonsodev/wgpu-video/blob/main/docs/thumbnails.md)
- [Migration guide](https://github.com/valonsodev/wgpu-video/blob/main/docs/migration.md)
