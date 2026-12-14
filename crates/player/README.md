# videox

Play local files, HTTP streams, and HLS in your own render loop. `videox` uses FFmpeg for decoding, CPAL for audio, and `libass` for styled subtitles. It works with any UI framework.

Install the [native dependencies](https://github.com/valonsodev/videox/blob/main/docs/build.md). Use `Player::open` for RGBA frames or `Player::builder` to supply a GPU device, configure audio and HDR, set HTTP headers, or register a wake callback.

- [Integrate a wgpu 30 or 31 host](https://github.com/valonsodev/videox/blob/main/docs/integration.md)
- [Playback controls, tracks, orientation, and fallbacks](https://github.com/valonsodev/videox/blob/main/docs/playback.md)
- [Generate seek-bar thumbnails](https://github.com/valonsodev/videox/blob/main/docs/thumbnails.md)
- [Migration guide](https://github.com/valonsodev/videox/blob/main/docs/migration.md)
