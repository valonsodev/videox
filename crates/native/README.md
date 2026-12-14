# wgpu-video-native

Native decoding, audio resampling, subtitle composition and GPU interoperability for [wgpu-video](https://github.com/valonsodev/wgpu-video). The build uses pkg-config to find FFmpeg, libass and platform libraries. See the [build guide](https://github.com/valonsodev/wgpu-video/blob/main/docs/build.md) for the full list.

Most applications should use the `wgpu-video` player. This lower-level crate leaves packet scheduling, clock management and device synchronization to the caller.
