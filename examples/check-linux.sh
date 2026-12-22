#!/usr/bin/env bash
# Run from a Wayland session with XWayland and Khronos validation installed.
set -euo pipefail
cd "$(dirname "$0")"
cargo build --locked --workspace
export VIDEO_MUTE=1 VIDEO_EXIT=1 VK_LAYER_VALIDATE_SYNC=1 VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
trial() {
    local file="target/$1.log" frames=$2 path=$3
    shift 3
    timeout 20 "$@" 2>&1 | tee "$file"
    grep -q ", frames: $frames, dropped: 0," "$file"
    grep -q "path: Some($path)" "$file"
    if [[ $path = Hardware ]]; then
        grep -q 'upload_bytes: 0, download_bytes: 0 }' "$file"
    fi
    if grep -Eq '^ERROR:|VK_ERROR_' "$file"; then exit 1; fi
}
trial wayland 144 Hardware target/debug/egui-player
grep -Eq 'feedback_count: [1-9]' target/wayland.log
trial zgui 144 Hardware target/debug/zgui-player
grep -Eq 'feedback_count: [1-9]' target/zgui.log
trial x11 144 Hardware env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET target/debug/egui-player
trial hdr 24 Hardware target/debug/hdr-player ../fixtures/hdr.mkv
trial software 24 Software env VIDEO_SOFTWARE=1 target/debug/egui-player ../fixtures/hdr.mkv
