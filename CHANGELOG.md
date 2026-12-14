# Changelog

## [Unreleased]

- Use `Player::builder` to configure audio, HTTP headers, GPU output and redraws.
- Select tracks with typed IDs. Pass `None` to turn off audio or embedded subtitles.
- Import textures through `wgpu-video-wgpu`. Enable `wgpu30`, `wgpu31` or both.
- Request seek previews independently of playback, with optional preview tracks and a host cache.
- Keep FFmpeg cancellation separate from source ownership so a worker can interrupt a read without sharing the demuxer.
- Cancel a pending frame step when playback resumes.
