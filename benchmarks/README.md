# Linux playback measurements

Recorded on 12 December 2026 on a Ryzen 9 5900X, GeForce RTX 3060 Ti (620.85.02), Hyprland Wayland session at 144 Hz, FFmpeg 9.1, libplacebo 7.387 and libass 0.17.5. The release egui host used wgpu 30. Each original trial played about 122 seconds of 3840 × 2160 HEVC Main 10 with audio muted at the output, animated ASS and an attached font. The clips loop a six-second synthetic scene. These measurements cover the NVDEC and Vulkan playback path. The original six runs preceded the swapchain synchronization fix, bundled egui fonts, additional audio output formats and seek improvements. The shorter runs below exercise the updated player.

## Seek-bar thumbnails

On 14 December 2026 the Ryzen 9 5900X ran the headless release benchmark on `fixtures/bench-24.mkv` (122 seconds of local 4K HEVC Main 10 at 24 fps). Each CPU row used a fresh process and 240 × 135 RGBA output. The default extractor uses four software slice threads. CPU seconds include all process threads, startup and teardown. Peak RSS includes codec surfaces, libraries and allocator overhead.

| CPU workload | First request ms | Next 24 p50 ms | Next 24 p95 ms | CPU seconds | Peak RSS MiB |
|---|---:|---:|---:|---:|---:|
| Fast, one thread | 31.890 | 26.714 | 27.573 | 0.690 | 214.4 |
| Fast, default | 19.334 | 12.267 | 14.551 | 0.758 | 214.6 |
| Fast worker, including wake and poll | 19.325 | 12.343 | 12.718 | 0.727 | 214.1 |
| Same keyframe, render again | 19.431 | 1.310 | 1.414 | 0.109 | 96.6 |
| Same keyframe, host cache hit | 19.492 | 0.007 | 0.009 | 0.078 | 97.0 |
| Pregenerated preview track | 0.824 | 0.133 | 0.141 | 0.041 | 62.8 |
| Accurate | 74.810 | 149.940 | 267.984 | 13.165 | 268.1 |
| Reopen for every fast request | 18.575 | 43.161 | 47.147 | 1.413 | 215.3 |
| Repeated paused player seeks | 70.382 | 167.869 | 262.441 | 13.066 | 373.8 |

Requests started at 137 ms and advanced by 7,919 ms modulo 120 seconds. Fast extraction received one picture per request on average. Accurate extraction received 25.68, including lookahead. Both rendered one. The player used its normal four codec threads with audio and subtitles disabled and returned the first frame meeting its seek threshold. These modes select different pictures. The first request includes opening and probing. Filesystem caches were uncontrolled.

The two same-keyframe trials advanced by 10 ms and decoded once in 25 requests. The cache trial includes seeking, reading the first packet and looking up the prepared key in a host hash map. Only the first request rendered. A seek on a network resource can cost much more. The separate MJPEG preview track held 62 pictures in 237,139 bytes. Its generation time is excluded.

On the RTX 3060 Ti, wgpu 31 with NVDEC took **267.080 ms** to prewarm after device negotiation. Over the next 96 fast requests, GPU lease extraction measured **3.693 ms p50 / 4.072 ms p95**. Including texture import and waiting for queue completion measured **4.599 ms p50 / 4.643 ms p95**. Both bridge probes exercised prewarming, reuse and retained textures with zero reported decoded pixel uploads or downloads.

In separate five-second trials with the player running, playback alone delivered 120 frames with zero drops, 2.440 CPU seconds and 355.7 MiB peak RSS. Adding a fast worker at 20 requests per second delivered all 100 previews and 120 playback frames with zero drops, 5.877 CPU seconds and 510.1 MiB peak RSS. The separate decoder still needs source-resolution reference frames even for small output. These single runs exclude GUI composition and network latency.

```sh
scripts/bench-media.sh
python3 scripts/thumbnail-bench.py
VIDEO_THUMBNAILS=1 cargo run --release -p wgpu-video-wgpu --features wgpu30 --example probe30 -- fixtures/main10.mkv
VIDEO_THUMBNAILS=1 cargo run --release -p wgpu-video-wgpu --features wgpu31 --example probe31 -- fixtures/main10.mkv
VIDEO_THUMBNAILS=bench cargo run --release -p wgpu-video-wgpu --features wgpu31 --example probe31 -- fixtures/bench-24.mkv
```

## Shared graphics queue

On 13 December 2026 the release egui host ran 12-second excerpts with the media and host workloads forced onto one internally synchronized graphics queue. The RTX 3060 Ti also supports separate queues. These runs exercise the synchronization path on NVIDIA. AMD and Intel systems still need hardware tests. Video was processed at 4K. The GPU measurements cover libplacebo passes only.

| fps | Frames delivered | Feedback samples | Dropped | CPU ms/frame | GPU passes ms/frame | p95 prediction error ms | p95 media skew ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [24](shared/wayland-24-1.json) | 290 | 290 | 0 | 4.394 | 0.691 | 0.142 | 16.056 |
| [60](shared/wayland-60-1.json) | 719 | 719 | 3 | 2.039 | 0.692 | 0.185 | 8.382 |

These trials used a 16.699 ms compositor refresh interval (about 59.88 Hz). That differs from the earlier 144 Hz runs. Neither shared-queue trial recorded decoded video uploads or downloads.

The [initial 60 fps run](shared/before-60.json) dropped 8 frames and measured 15.668 ms of p95 absolute media skew. Its [trace](shared/before-60.csv) shows repeated jumps near the refresh boundary. For closely matched display and video rates, the player now selects the closest frame with a small tolerance for clock jitter. The [new trace](shared/wayland-60-1.csv) shows 3 drops and 8.382 ms of p95 absolute media skew. Each configuration ran once. Startup phase and background load can change these results.

## Earlier dual-queue build

The updated egui release played 32-second excerpts from the same clips. Each run includes startup. The compositor returned one presentation timestamp per delivered frame. All but one frame in each run used an audio device clock. Both reported zero decoded pixel transfers through host memory. Other local tests were running during these measurements.

| fps | Frames | Audio clock frames | Dropped | CPU ms/frame | GPU passes ms/frame | p95 prediction error ms | p95 media skew ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [24](current/wayland-24-1.json) | 770 | 769 | 0 | 3.841 | 0.692 | 0.114 | 6.633 |
| [60](current/wayland-60-1.json) | 1922 | 1921 | 0 | 1.985 | 0.693 | 0.239 | 6.604 |

GPU pass cost covers libplacebo rendering. Full process CPU time and GPU pass time have different scopes, as described below.

## Original trials

| fps | Run | Frames presented | Dropped | CPU ms/frame | GPU passes ms/frame | p95 prediction error ms | p95 media skew ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 24 | 1 | 2930 | 0 | 2.679 | 0.687 | 0.111 | 6.584 |
| 24 | 2 | 2930 | 0 | 2.628 | 0.690 | 0.107 | 6.559 |
| 24 | 3 | 2930 | 0 | 2.630 | 0.692 | 0.106 | 6.601 |
| 60 | 1 | 7322 | 0 | 1.346 | 0.691 | 0.108 | 6.597 |
| 60 | 2 | 7321 | 1 | 1.703 | 0.692 | 0.850 | 6.656 |
| 60 | 3 | 7322 | 0 | 1.307 | 0.692 | 0.107 | 6.594 |

The compositor returned feedback for all 30,755 presented frames. The scheduler dropped one frame across the six trials.

The second 60 fps run overlapped a local build and fixture generation. Its maximum media skew reached 25.253 ms. The other five runs stayed below 7.8 ms. Background load was uncontrolled, so these numbers describe this system and workload.

- CPU cost uses process user plus system time divided by delivered frames. It includes startup, decoding, audio, GUI and presentation work in the process. The host requested a 1024 × 620 logical window. Video processing ran at source resolution.
- GPU cost sums libplacebo's most recent asynchronous per-pass GPU timings. It estimates the conversion, scaling and overlay work. It excludes NVDEC, CUDA transfers, the host egui pass and the desktop compositor. GPU work can overlap CPU work.
- Each CSV row contains `present,frame_id,prediction_error_us,media_skew_us,refresh_us`. Prediction error is the compositor timestamp minus the predicted display time. Media skew estimates the media clock at that timestamp minus the chosen frame PTS. It includes refresh quantization. It does not measure optical display latency or physical speaker output. The JSON timing percentiles use absolute values after skipping the first two seconds of frame IDs. CPU and GPU figures use the full run.
- All six runs reported zero decoded-frame upload and download bytes. Subtitle masks are counted separately.

## Check the transfers

The headless probes exercise the same hardware decode, conversion and texture import path. The probe reads a four-byte aggregate from a diagnostic compute shader at startup and during drain. It does not read video pixels back to the CPU.

On the 144-frame clip, [CUPTI](cuda.csv) recorded 288 device-to-device and 288 device-to-array transfers, each category totaling 3,583,180,800 bytes. No host transfers or dropped records were observed. The [Vulkan API dump summary](vulkan-trace.json) shows small subtitle and shader table uploads and no image-to-buffer readback. This path keeps decoded pixels on the GPU and still performs copies within GPU memory. The API traces have no visibility into private driver behavior.

## Reproduce

Generate the [test fixtures](../docs/build.md) first. For the original 4K resolution, run `scripts/fixture.sh` without setting `SIZE`. The egui timing runs require a separate host checkout at `../wgpu-video-examples`, which is outside this repository. You can run the thumbnail benchmarks and GPU probes without that checkout. These commands overwrite matching measurements. The timing runs need a Wayland compositor with presentation-time support. The validation script requires the Khronos validation and LunarG API dump layers and a driver with internally synchronized queues. The CUDA collector requires NVIDIA CUPTI and uses `CUDA_PATH` or `/opt/cuda`.

```sh
cargo build --release --manifest-path ../wgpu-video-examples/Cargo.toml --bin egui-player
scripts/bench-media.sh
python3 scripts/bench.py 3
python3 scripts/bench.py 1 --out benchmarks/current --seconds 32
WGPU_VIDEO_QUEUE=shared python3 scripts/bench.py 1 --out benchmarks/shared --seconds 12
scripts/validate.sh
scripts/cuda-trace.sh
```

The full clip has 186 ms more video than audio at 24 fps. The last clock status can therefore describe a silent tail. The current benchmark requires at least 95% of delivered frames to have a valid audio clock, and logs the actual count. It rejects missing compositor feedback, decoded image transfers and logged errors.

## Playback and GPU validation

The six-second 4K Main 10 clip played through egui on Wayland and XWayland and through zgui on Wayland. All three used NVDEC with an active audio clock, 144 delivered frames and zero drops. The egui and zgui Wayland hosts each recorded 144 presentation feedback samples. The zgui host associates surface timestamps with the most recent submission. A separate shared-queue zgui run delivered 144 frames and reported 143 timestamps. XWayland used predicted timing.

Both wgpu versions passed the Vulkan validation probes with separate queues and with a forced single internally synchronized queue on the same NVIDIA adapter. The concurrent probe performed 767 and 805 device-wide waits respectively on wgpu 30 and 783 and 815 on wgpu 31 while two players shared a device and sought to four positions each. It sampled all eight retained texture views after dropping the players. The validation layer reported no errors.

The separate HDR host selected a BT.2100 PQ RGB10A2 surface for the 640 × 360 HDR fixture. The display supplied no luminance information, so physical HDR output remains unverified. Forced software playback converted the same clip to SDR and uploaded 24 frames.
