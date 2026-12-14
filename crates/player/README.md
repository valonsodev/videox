# wgpu-video

Play local files, HTTP streams and HLS in a Rust application that owns its render loop. The player decodes with FFmpeg, plays audio through CPAL and renders styled subtitles with libass.

Install the [native dependencies](https://github.com/valonsodev/wgpu-video/blob/main/docs/build.md) before building. Use `Player::open` for RGBA frames or `Player::builder` to configure the device and redraw callback.

- [Integrate a wgpu 30 or 31 renderer](https://github.com/valonsodev/wgpu-video/blob/main/docs/integration.md)
- [Choose tracks and control playback](https://github.com/valonsodev/wgpu-video/blob/main/docs/playback.md)
- [Generate seek previews](https://github.com/valonsodev/wgpu-video/blob/main/docs/thumbnails.md)
