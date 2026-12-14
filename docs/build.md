# Build and test

Install stable Rust with edition 2024 support, a C11 compiler and pkg-config. The native build looks for development files for FFmpeg (avformat, avcodec, avutil, avfilter, swresample and swscale) and libass. If you installed them outside the system search path, set `PKG_CONFIG_PATH` to the directory containing their `.pc` files.

FFmpeg determines which codecs, hardware decoders and network protocols you can use. Software HDR conversion needs the zscale and tonemap filters.

## Platform dependencies

On Linux, install the ALSA development files, Vulkan headers and loader, and libplacebo with Vulkan support. The tested setup used FFmpeg 9.1, libass 0.17.5, libplacebo 7.387 and Vulkan 1.4.363. Older distributions may lack the queue flag fields in FFmpeg or libplacebo. The Vulkan headers must define `VK_KHR_internally_synchronized_queues`. At runtime you can run without that extension if the driver exposes two graphics queues and FFmpeg provides queue lock callbacks.

On Windows, use the Windows SDK or the MSYS2 UCRT64 toolchain and a D3D11 build of libplacebo. On macOS, install Xcode for Metal and Core Image. See the [CI workflow](../.github/workflows/ci.yml) for package names on each runner.

## Local checks

Run these commands from the repository root. The scripts generate synthetic media in `fixtures/` and overwrite files with matching names. They need Bash, fontconfig, DejaVu Sans, ffmpeg and ffprobe. Enable libx264, libx265 and libopus in FFmpeg. Python 3 runs the HTTP and HLS tests on loopback.

```sh
cargo build --locked --workspace --all-features
SIZE=640x360 scripts/fixture.sh
scripts/formats.sh
scripts/hdr.sh
scripts/hls.sh
cargo test --locked --workspace --all-features -- --include-ignored
python3 scripts/network.py
# Linux, with AddressSanitizer and UndefinedBehaviorSanitizer
scripts/native-test.sh
# With an active audio device, simulate output loss and verify recovery
VIDEO_TEST_AUDIO=1 cargo test -p wgpu-video recover_audio_device -- --ignored
```

## Check GPU playback

The probes fail if playback falls back to software. They import the frames, keep an older texture alive through subsequent decode work, and compute a small aggregate in a shader.

```sh
cargo run -p wgpu-video-wgpu --features wgpu30 --example probe30 -- fixtures/main10.mkv
cargo run -p wgpu-video-wgpu --features wgpu31 --example probe31 -- fixtures/main10.mkv
VIDEO_HDR=1 cargo run -p wgpu-video-wgpu --features wgpu31 --example probe31 -- fixtures/hdr.mkv
```
