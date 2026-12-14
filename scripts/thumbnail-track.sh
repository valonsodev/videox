#!/usr/bin/env bash
# Preserve the source's keyframe spacing in an independent all-intra preview.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo "usage: $0 input-video preview.mkv" >&2
    exit 2
fi
ffmpeg -nostdin -n -v error -skip_frame nokey -i "$1" -map 0:V:0 \
    -map_metadata -1 -map_chapters -1 -fps_mode passthrough \
    -vf scale=240:135:force_original_aspect_ratio=decrease:reset_sar=1 \
    -c:v mjpeg -threads 1 -q:v 3 "$2"
