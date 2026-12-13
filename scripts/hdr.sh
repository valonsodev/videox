#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p fixtures
# Convert SDR bars into a tagged BT.2020/PQ 10-bit signal.
ffmpeg -v error -y -f lavfi -i smptebars=s=640x360:r=24:d=1 \
 -vf "zscale=matrixin=709:transferin=709:primariesin=709:matrix=2020_ncl:transfer=smpte2084:primaries=2020:npl=203,format=yuv420p10le" \
 -c:v libx265 -preset ultrafast -x265-params 'pools=3:log-level=error' \
 -color_trc smpte2084 -color_primaries bt2020 -colorspace bt2020nc fixtures/hdr.mkv
