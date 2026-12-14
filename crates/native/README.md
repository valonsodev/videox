# videox-native

Use `videox-native` when you want to read packets and schedule decoded frames yourself. For a player that handles timing, audio output, and seeking, use [`videox`](https://github.com/valonsodev/videox).

Install the [native dependencies](https://github.com/valonsodev/videox/blob/main/docs/build.md), then open a `Source`. Call `Source::read` to get a `Packet` and use `packet.stream()` to route it to the matching decoder.

- `VideoDecoder` renders video frames and composites subtitles.
- `AudioDecoder` returns interleaved `f32` samples at the requested rate and channel count.
- `ThumbnailVideo` holds a picture while you decode the next one.

For GPU output, keep each `GpuFrame` alive until the last GPU read finishes. The [native rendering guide](https://github.com/valonsodev/videox/blob/main/docs/integration.md#native-rendering-without-wgpu) covers device ownership and Vulkan synchronization.
