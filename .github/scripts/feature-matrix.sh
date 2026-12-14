#!/usr/bin/env bash
# Verify workspace feature combinations and player crate independence,
# including the additive wgpu30 and wgpu31 features on wgpu-video-wgpu.
set -euo pipefail

cd "$(dirname "$0")/../.."

check_only=0
if [[ ${1:-} == "--check-only" ]]; then
  check_only=1
fi

echo "==> Checking wgpu-video independence (no UI or wgpu crates)"
deps=$(cargo tree --locked -p wgpu-video --prefix none)
if printf '%s\n' "$deps" | grep -Eq '^(egui|wgpu|winit|zgui|iced|gpui|bevy) v'; then
  echo "error: wgpu-video unexpectedly depends on a host UI or wgpu crate:" >&2
  printf '%s\n' "$deps" | grep -E '^(egui|wgpu|winit|zgui|iced|gpui|bevy) v' >&2
  exit 1
fi

echo "==> Checking core, native and player crates (no-default-features and default)"
for pkg in wgpu-video-core wgpu-video-native wgpu-video; do
  cargo check --locked -p "$pkg" --no-default-features --all-targets
  cargo check --locked -p "$pkg" --all-targets
done

echo "==> Checking wgpu-video-wgpu additive feature matrix"
# 1. Empty default feature set
cargo check --locked -p wgpu-video-wgpu --no-default-features --all-targets
# 2. wgpu30 only (library, unit tests, probe30 example)
cargo check --locked -p wgpu-video-wgpu --no-default-features --features wgpu30 --lib --tests --example probe30
# 3. wgpu31 only (library, unit tests, probe31 example)
cargo check --locked -p wgpu-video-wgpu --no-default-features --features wgpu31 --lib --tests --example probe31
# 4. Both additive features together (all targets including both probes)
cargo check --locked -p wgpu-video-wgpu --all-features --all-targets

if (( check_only == 0 )); then
  echo "==> Running wgpu-video-wgpu unit tests across feature combinations"
  cargo test --locked -p wgpu-video-wgpu --no-default-features --lib
  cargo test --locked -p wgpu-video-wgpu --no-default-features --features wgpu30 --lib
  cargo test --locked -p wgpu-video-wgpu --no-default-features --features wgpu31 --lib
  cargo test --locked -p wgpu-video-wgpu --all-features --lib
fi

echo "Feature matrix checks passed."
