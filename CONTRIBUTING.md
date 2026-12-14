# Contributing to wgpu-video

## Prerequisites

Install stable Rust with edition 2024 support, a C11 compiler, `pkg-config`, and the native libraries for your platform (FFmpeg, `libass`, and `libplacebo` on Linux and Windows). See [docs/build.md](docs/build.md) for system package names and tested versions.

## Local checks before opening a PR

Run these commands from the repository root. Pass a clean temporary target directory when running `cargo package` or `cargo publish --dry-run` so Cargo's temporary registry cannot pick up a stale archive built earlier at the same version.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo clippy --locked -p wgpu-video-wgpu --no-default-features --all-targets -- -D warnings
cargo xtask features
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --all-features --no-deps
cargo package --locked --workspace --exclude xtask --all-features --target-dir "$(mktemp -d)"
```

On Linux, generate the synthetic fixtures and run the full media, doctest, sanitizer, and loopback network suites. Keep generated files under `fixtures/` and `target/` out of commits.

```sh
cargo xtask fixtures --size 640x360
cargo test --locked --workspace --all-features -- --include-ignored
cargo test --locked --workspace --all-features --doc
cargo xtask native-test
cargo xtask network
```

CI also runs these tools. The semver check skips crates that have no published crates.io release or matching git tag yet.

```sh
cargo nextest run --locked --workspace --all-features --run-ignored all
cargo deny --locked --all-features check
cargo xtask semver
```

On Windows with MSYS2 UCRT64, run the DLL preflight script if a test executable exits with `0xc0000135`.

```sh
.github/scripts/check-windows-dlls.sh --verbose
```

Run `cargo xtask help` to list every development task. On a machine with a hardware decoder, run the GPU probes described in [docs/build.md](docs/build.md#gpu-probes) before changing interop, synchronization, or decoder selection.

## Manual release workflow

Releases are triggered manually from GitHub Actions. No workflow publishes crates or creates tags automatically on push.

1. Run the `Release PR` workflow (`workflow_dispatch`) to let `release-plz` open or update a draft pull request bumping the shared workspace version and updating [CHANGELOG.md](CHANGELOG.md). GitHub Actions needs permission to create pull requests, or you can configure `RELEASE_PLZ_TOKEN` with that permission. Review the version bump and changelog diff before merging.
2. Verify local packaging and dry-run publication against a fresh temporary target directory so stale same-version archives cannot mask packaging regressions.

```sh
cargo package --locked --workspace --exclude xtask --all-features --target-dir "$(mktemp -d)"
cargo publish --dry-run --locked --workspace --all-features --target-dir "$(mktemp -d)"
```

3. Run the `Release` workflow (`workflow_dispatch`) from `main`. Every run repeats the full CI workflow first and executes `cargo publish --locked --workspace --all-features --dry-run`. The default `dry-run` mode stops there.
4. To create a draft GitHub release without publishing to crates.io, select `github-release-only` and enter the exact workspace version with a leading `v` (such as `v0.1.0`) in the `confirm` input.
5. To publish all four workspace crates and prepare the draft GitHub release in one run, select `publish-crates-io` and enter the same `v` tag in `confirm`. Configure `CARGO_REGISTRY_TOKEN` in the `release` GitHub environment first. Review the draft release before publishing it.
