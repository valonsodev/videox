# Build and test

Install stable Rust with edition 2024 support, a C11 compiler, and `pkg-config`. The native build probes FFmpeg (`libavformat`, `libavcodec`, `libavutil`, `libavfilter`, `libswresample`, `libswscale`) and `libass`. When those `.pc` files live outside the default search path, point `PKG_CONFIG_PATH` at their directory.

FFmpeg controls which codecs, hardware decoders, and network protocols are available. Software HDR tone mapping needs the `zscale` and `tonemap` filters.

## Platform dependencies

On Linux, install ALSA development files, Vulkan headers and loader, and `libplacebo` with Vulkan support. Development used FFmpeg 9.1, `libass` 0.17.5, `libplacebo` 7.387, and Vulkan 1.4.363. Older distributions can lack the queue flag fields expected by FFmpeg or `libplacebo`. Build-time Vulkan headers need `VK_KHR_internally_synchronized_queues`. At runtime, a driver without that extension still works when it exposes two queues on a graphics and compute family and FFmpeg provides queue lock callbacks.

On Windows, use the MSYS2 UCRT64 toolchain (or the Windows SDK) and a D3D11 build of `libplacebo`. On macOS, install Xcode for Metal and Core Image along with `pkgconf`, `ffmpeg`, and `libass`. See the [CI workflow](../.github/workflows/ci.yml) for the exact package lists on Arch Linux, macOS, and MSYS2 UCRT64.

When building documentation on docs.rs or without native SDKs, setting `DOCS_RS=1` skips compiling the C shim and probing `pkg-config` so rustdoc checks the Rust API declarations directly.

## Local checks

Run these commands from the repository root. `cargo xtask fixtures` writes synthetic media under `fixtures/` and overwrites matching filenames. It needs `fontconfig`, DejaVu Sans, and `ffmpeg` and `ffprobe` with `libx264`, `libx265`, `libopus`, and `zscale`. Without `--size`, `fixtures/main10.mkv` is 3840x2160. Run `cargo xtask help` for every task and option.

```sh
cargo build --locked --workspace --all-features
cargo xtask fixtures --size 640x360
cargo test --locked --workspace --all-features -- --include-ignored
cargo test --locked --workspace --all-features --doc
cargo xtask network
# Linux with AddressSanitizer and UndefinedBehaviorSanitizer
cargo xtask native-test
# With an active audio output, simulate device loss and check recovery
VIDEO_TEST_AUDIO=1 cargo test -p wgpu-video recover_audio_device -- --ignored
```

To check packaged archives locally without reusing an older archive of the same version from Cargo's temporary registry, pass a fresh temporary target directory.

```sh
cargo package --locked --workspace --exclude xtask --all-features --target-dir "$(mktemp -d)"
```

## Runtime environment options

On Linux Vulkan, two environment variables override the default device and decoder policies.

`WGPU_VIDEO_QUEUE=shared` forces the host and media renderer onto queue index 0 with `VK_KHR_internally_synchronized_queues`. Leaving it unset uses `Auto`, which prefers two queues on a graphics and compute family and falls back to a shared queue only when the family exposes a single queue.

`WGPU_VIDEO_DECODER=software` forces software decoding on Linux Vulkan. Leaving it unset selects NVDEC on NVIDIA, or Vulkan Video on other adapters when both device extensions and a video decode queue support the stream codec (H.264, HEVC, AV1, or VP9), falling back to VA-API. Setting any other value bypasses Vulkan Video and uses NVDEC on NVIDIA or VA-API on other adapters.

## GPU probes

The `probe30` and `probe31` examples in `wgpu-video-wgpu` require hardware decoding with zero host pixel transfers (`download_bytes == 0` and `upload_bytes == 0`). They import rendered textures, retain an earlier texture across later decode work, and read a small compute aggregate to confirm non-empty output. Set `VIDEO_HDR=1` to probe BT.2100 PQ HDR output, `VIDEO_THUMBNAILS=1` to probe GPU thumbnail imports, or `VIDEO_STRESS=1` on Linux to test concurrent players across `vkDeviceWaitIdle`.

```sh
cargo run -p wgpu-video-wgpu --features wgpu30 --example probe30 -- fixtures/main10.mkv
cargo run -p wgpu-video-wgpu --features wgpu31 --example probe31 -- fixtures/main10.mkv
VIDEO_HDR=1 cargo run -p wgpu-video-wgpu --features wgpu31 --example probe31 -- fixtures/hdr.mkv
```

The xtask runs both probes across every mode and checks the results. Run `cargo xtask fixtures` first, and keep the default 4K `main10.mkv` for a realistic load. Logs go to `target/xtask/`.

```sh
# Release builds of probe30 and probe31: playback, HDR, thumbnails, and on
# Linux, concurrent players and the shared queue. --formats also reports the
# decode path for each file in fixtures/formats.
cargo xtask probe --formats
# Debug probes under VK_LAYER_KHRONOS_validation with synchronization checks.
# --trace also records VK_LAYER_LUNARG_api_dump and fails on GPU-to-host image copies.
cargo xtask validate --trace
# NVIDIA: record CUDA copies with CUPTI and fail on any host transfer.
cargo xtask cuda-trace
```

`validate` needs the Khronos validation layer, and `--trace` also needs the LunarG API dump layer from `vulkan-extra-layers`. Point `VK_ADD_LAYER_PATH` at their manifests when they are not installed system-wide. `cuda-trace` needs CUPTI from the CUDA toolkit under `CUDA_PATH` (default `/opt/cuda`).

CI runs builds, unit tests, and example compilation on Linux, Windows (MSYS2 UCRT64), and macOS without GPU hardware. Run these probes on target hardware when validating drivers or GPU changes.
