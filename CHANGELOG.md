# Changelog

All notable changes are recorded here. See the [migration guide](docs/migration.md) for code examples covering upgrades from earlier revisions.

## [Unreleased]

- Moved native Vulkan probing, logical device ownership, and synchronization to Rust using `ash`. The public device API is unchanged.
- Moved Direct3D resource sharing and synchronization to `windows`, Metal and Core Image rendering to `objc2`, and CUDA adapter lookup to `libloading`.
- Moved CPU subtitle blending, palette expansion, thumbnail rotation, timestamp handling, and decoder fallback into Rust. Audio conversion writes directly into a Rust-owned buffer.

- Renamed the workspace and crate prefix from `wgpu-video` to `videox`. See the [migration guide](docs/migration.md) for updated imports and environment variables.

- Replaced `Options` and `Player::with_options` with `Player::builder` accepting `Location` (`&str`, `String`, `&Path`, `PathBuf`), validated `Headers`, audio toggle, HDR mode, native device, and wake callback. `Debug` on `Location` and `Headers` redacts credentials, query strings, fragments, and header values.
- Replaced raw `i32` track indices and `-1` sentinels with `VideoTrackId`, `AudioTrackId`, `SubtitleTrackId`, `Selection` with `Option` audio and subtitle fields, `MediaInfoExt`, `Variant`, and `Quality::Fixed`.
- Added signed `Timestamp` and `SubtitleDelay` types for seeking, playhead reporting, subtitle offsets, and thumbnail requests.
- Replaced `anyhow::Error` on public `videox` APIs with typed `Error`, `MediaError`, and `PlaybackError` on `Event::Error`. Renamed `Path` to `DecodePath` and `Event::Path` to `Event::DecodePath`. Marked public result, event, stat, and option enums and structs `#[non_exhaustive]`.
- Replaced the shell and Python development scripts with `cargo xtask` tasks for fixtures, feature and semver checks, sanitizer and loopback network tests, and GPU probes with Vulkan validation and CUDA copy tracing.
- Unified `wgpu-video-gpu`, `wgpu-video-wgpu30`, and `wgpu-video-wgpu31` into `videox-wgpu` with empty default features and additive `wgpu30` and `wgpu31` modules.
- Split the native `Decoder` into `VideoDecoder`, `AudioDecoder`, and `ThumbnailVideo`, made `Packet::stream()` a read-only getter with source-origin validation, changed `send` to borrow `Option<&Packet>` immutably, and moved embedded subtitle routing to `VideoDecoder::send_subtitle`.
- Decoupled FFmpeg `Interrupt` from `Source` ownership using a `Weak<AtomicBool>` so workers can cancel blocking reads without sharing `AVFormatContext`.
- Moved Vulkan 1.3 queue and decoder selection policy and cross-platform GPU slot pooling into Rust, retaining up to 8 retired slots per decoder keyed by dimensions and SDR or HDR format.
- Bounded pending playback restarts to a single coalesced slot, cancelled pending frame steps on `play()` or restart, kept failed pipelines paused after `Event::Error` until a new pipeline starts, and allowed enabling audio later via `select_audio` or `select` after opening with `audio(false)`.
- Added independent seek-bar thumbnail builders (`ThumbnailDecoder::builder`, `Player::thumbnails`), optional preview tracks, `PreparedThumbnail` host cache keys, and typed worker cancellation (`Error::Cancelled`, `Cancellation::check`).
- Added `DOCS_RS=1` documentation build support, CI checks for Arch Linux, macOS, and Windows (MSYS2 UCRT64), `cargo-deny`, `cargo-semver-checks`, and manual `Release PR` and `Release` workflows.
