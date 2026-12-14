#!/usr/bin/env bash
# Run cargo-semver-checks for workspace crates when a published or tagged
# baseline exists. Prior to the first crates.io release or v*.*.* tag, logs a
# clear notice and exits 0 unless --strict-baseline is passed.
set -euo pipefail

cd "$(dirname "$0")/../.."

strict_baseline=0
if [[ ${1:-} == "--strict-baseline" ]]; then
  strict_baseline=1
fi

if ! command -v cargo-semver-checks >/dev/null 2>&1; then
  echo "error: cargo-semver-checks is not installed" >&2
  exit 1
fi

# Sparse crates.io index path for a crate name (per Cargo sparse registry spec).
crates_io_index_url() {
  local name=${1,,}
  local len=${#name}
  if (( len == 1 )); then
    printf 'https://index.crates.io/1/%s' "$name"
  elif (( len == 2 )); then
    printf 'https://index.crates.io/2/%s' "$name"
  elif (( len == 3 )); then
    printf 'https://index.crates.io/3/%s/%s' "${name:0:1}" "$name"
  else
    printf 'https://index.crates.io/%s/%s/%s' "${name:0:2}" "${name:2:2}" "$name"
  fi
}

is_published_on_crates_io() {
  local name=$1
  local url
  url=$(crates_io_index_url "$name")
  curl -fsSI --connect-timeout 5 --max-time 10 "$url" >/dev/null 2>&1
}

latest_release_tag() {
  git tag -l 'v[0-9]*.[0-9]*.[0-9]*' --sort=-v:refname | head -n 1 || true
}

tag_has_crate() {
  local tag=$1
  local manifest=$2
  git cat-file -e "${tag}:${manifest}" 2>/dev/null
}

# Crate name and manifest path relative to repo root.
crates=(
  "wgpu-video-core:crates/core/Cargo.toml"
  "wgpu-video-native:crates/native/Cargo.toml"
  "wgpu-video:crates/player/Cargo.toml"
  "wgpu-video-wgpu:crates/wgpu/Cargo.toml"
)

latest_tag=$(latest_release_tag)
checked=0
skipped=0

summary() {
  echo "$1"
  if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then
    echo "$1" >> "$GITHUB_STEP_SUMMARY"
  fi
}

if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then
  echo "### Semver checks" >> "$GITHUB_STEP_SUMMARY"
fi

run_check() {
  local pkg=$1
  shift
  if [[ $pkg == "wgpu-video-wgpu" ]]; then
    # Default features are empty; check each additive feature and their union.
    cargo semver-checks check-release --package "$pkg" --only-explicit-features --features wgpu30 "$@"
    cargo semver-checks check-release --package "$pkg" --only-explicit-features --features wgpu31 "$@"
    cargo semver-checks check-release --package "$pkg" --all-features "$@"
  else
    cargo semver-checks check-release --package "$pkg" --all-features "$@"
  fi
}

for entry in "${crates[@]}"; do
  pkg=${entry%%:*}
  manifest=${entry#*:}

  if is_published_on_crates_io "$pkg"; then
    summary "- \`$pkg\`: checking against crates.io baseline"
    run_check "$pkg"
    checked=$((checked + 1))
  elif [[ -n $latest_tag ]] && tag_has_crate "$latest_tag" "$manifest"; then
    summary "- \`$pkg\`: not yet on crates.io; checking against git tag \`$latest_tag\`"
    run_check "$pkg" --baseline-rev "$latest_tag"
    checked=$((checked + 1))
  else
    summary "- \`$pkg\`: skipped (no crates.io release and no git release tag containing \`$manifest\`)"
    skipped=$((skipped + 1))
  fi
done

if (( checked == 0 )); then
  if (( strict_baseline == 1 )); then
    echo "error: no semver baselines found and --strict-baseline was specified" >&2
    exit 1
  fi
  echo "No semver baselines exist yet ($skipped crates skipped); nothing to compare."
else
  echo "Semver checks completed: $checked checked, $skipped skipped."
fi
