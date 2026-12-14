# Contributing to wgpu-video

## Prerequisites

Install stable Rust (edition 2024), a C11 compiler, `pkg-config`, and the platform native libraries (FFmpeg, `libass`, and `libplacebo` on Linux/Windows). See [docs/build.md](docs/build.md) for distribution details and package versions.

## Local checks before opening a PR

Run the checks from the repository root. Cargo verifies the archives from a clean checkout.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo clippy --locked -p wgpu-video-wgpu --no-default-features --all-targets -- -D warnings
.github/scripts/feature-matrix.sh
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --all-features --no-deps
cargo package --locked --workspace --all-features
```

On Linux, generate the fixtures and run the media and network tests. Keep generated files under `fixtures/` and `target/` out of commits.

```sh
SIZE=640x360 scripts/fixture.sh
scripts/formats.sh
scripts/hdr.sh
scripts/hls.sh
cargo test --locked --workspace --all-features -- --include-ignored
scripts/native-test.sh
python3 scripts/network.py
```

CI also runs these optional tools. The semver check skips crates that have no published or tagged version yet.

```sh
cargo nextest run --locked --workspace --all-features --run-ignored all
cargo deny --locked --all-features check
.github/scripts/semver-check.sh
```

On MSYS2 UCRT64, run the DLL diagnostic if a test exits with `0xc0000135`.

```sh
.github/scripts/check-windows-dlls.sh --verbose
```

## Releases

Run **Release PR** from GitHub Actions to prepare a draft version update with release-plz. Review the shared version and [changelog](CHANGELOG.md) before merging. GitHub Actions needs permission to open pull requests, or you can configure a `RELEASE_PLZ_TOKEN` with that permission.

Run **Release** from `main` to repeat CI and check the workspace with `cargo publish --dry-run`. The default mode stops there.

To create a draft GitHub release, choose `github-release-only` and enter the workspace version with a leading `v`. To publish all four crates and prepare the draft in one run, choose `publish-crates-io` instead. That mode needs a crates.io token in the `release` environment as `CARGO_REGISTRY_TOKEN`. Review the draft before making it public.
