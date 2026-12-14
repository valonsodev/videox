#!/usr/bin/env bash
# Requires the Vulkan Khronos validation and LunarG API dump layers.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --workspace --all-features --examples
mkdir -p benchmarks
for v in 30 31; do
  VK_LAYER_VALIDATE_SYNC=1 VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation \
    target/debug/examples/probe$v fixtures/main10.mkv 2>&1 | tee "target/validation-$v.log"
  VIDEO_STRESS=1 VK_LAYER_VALIDATE_SYNC=1 VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation \
    timeout 45 target/debug/examples/probe$v fixtures/main10.mkv 2>&1 | tee "target/stress-$v.log"
  WGPU_VIDEO_QUEUE=shared VIDEO_STRESS=1 VK_LAYER_VALIDATE_SYNC=1 VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation \
    timeout 45 target/debug/examples/probe$v fixtures/main10.mkv 2>&1 | tee "target/shared-$v.log"
  grep -q 'concurrent playback passed' "target/shared-$v.log"
  if grep -Eq '^ERROR:|VK_ERROR_' "target/validation-$v.log" "target/stress-$v.log" "target/shared-$v.log"; then exit 1; fi
  grep -q 'concurrent playback passed' "target/stress-$v.log"
done
VIDEO_HDR=1 VK_LAYER_VALIDATE_SYNC=1 VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation \
  target/debug/examples/probe31 fixtures/hdr.mkv 2>&1 | tee target/validation-hdr.log
if grep -q '^ERROR:' target/validation-hdr.log; then exit 1; fi
VK_INSTANCE_LAYERS=VK_LAYER_LUNARG_api_dump target/debug/examples/probe31 fixtures/main10.mkv >target/vk-dump.txt
python3 scripts/trace.py target/vk-dump.txt >benchmarks/vulkan-trace.json
