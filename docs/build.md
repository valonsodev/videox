# Build and test

Install stable Rust with edition 2024 support, a C11 compiler, and `pkg-config`. The native build probes FFmpeg (`libavformat`, `libavcodec`, `libavutil`, `libavfilter`, `libswresample`, `libswscale`) and `libass`. When those `.pc` files live outside the default search path, point `PKG_CONFIG_PATH` at their directory.

FFmpeg controls which codecs, hardware decoders, and network protocols are available. Software HDR tone mapping needs the `zscale` and `tonemap` filters.

## Platform dependencies

| Platform | Install |
| --- | --- |
| Linux | ALSA development files, Vulkan headers and loader, and `libplacebo` with Vulkan support |
| Windows | MSYS2 UCRT64 or the Windows SDK, and `libplacebo` with D3D11 support |
| macOS | Xcode for Metal and Core Image, plus `pkgconf`, `ffmpeg`, and `libass` |

The [package lists](../.github/workflows/ci.yml) cover Arch Linux, MSYS2 UCRT64, and macOS.

On Linux, the Vulkan headers must define `VK_KHR_internally_synchronized_queues`. A driver without that extension can use two queues in the same graphics and compute family if FFmpeg provides queue lock callbacks. If the compiler reports missing queue flag fields, check your FFmpeg and `libplacebo` headers.

To build API documentation without the native SDKs, set `DOCS_RS=1`. This skips the C build and `pkg-config` checks.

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
VIDEO_TEST_AUDIO=1 cargo test -p videox recover_audio_device -- --ignored
```

Use a fresh target directory to keep Cargo from reusing a package archive with the same version.

```sh
cargo package --locked --workspace --exclude xtask --all-features --target-dir "$(mktemp -d)"
```

## Runtime environment options

On Linux, set these variables before creating the Vulkan device.

| Variable | Effect |
| --- | --- |
| `VIDEOX_QUEUE=shared` | Use queue 0 for both rendering and playback. Requires `VK_KHR_internally_synchronized_queues`. |
| `VIDEOX_DECODER=software` | Disable hardware decoding. |

By default, the player prefers two queues and shares one when the queue family exposes only one.

NVIDIA adapters use NVDEC. Other adapters use Vulkan Video for H.264, HEVC, AV1, or VP9 when both the device extensions and a decode queue support the codec. Otherwise they use VA-API. Any value of `VIDEOX_DECODER` other than `software` bypasses Vulkan Video and selects NVDEC or VA-API.

## GPU probes

The `probe30` and `probe31` examples in `videox-wgpu` require hardware decoding with zero host pixel transfers (`download_bytes == 0` and `upload_bytes == 0`). They import rendered textures, retain an earlier texture across later decode work, and read a small compute aggregate to confirm non-empty output. Set `VIDEO_HDR=1` to probe BT.2100 PQ HDR output, `VIDEO_THUMBNAILS=1` to probe GPU thumbnail imports, or `VIDEO_STRESS=1` on Linux to test concurrent players across `vkDeviceWaitIdle`.

```sh
cargo run -p videox-wgpu --features wgpu30 --example probe30 -- fixtures/main10.mkv
cargo run -p videox-wgpu --features wgpu31 --example probe31 -- fixtures/main10.mkv
VIDEO_HDR=1 cargo run -p videox-wgpu --features wgpu31 --example probe31 -- fixtures/hdr.mkv
```

Run `cargo xtask fixtures` first. Omit `--size` to test 4K playback. The following commands run both probes and save logs in `target/xtask/`.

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
