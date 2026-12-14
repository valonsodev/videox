#!/usr/bin/env bash
# Small variable-rate video with B-frames, sparse keyframes and non-square pixels.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p fixtures
ffmpeg -v error -y -f lavfi -i testsrc2=s=160x120:r=24:d=4 \
  -vf "select='if(lt(t,2),1,not(mod(n,3)))',setsar=4/3" -fps_mode vfr \
  -c:v libx264 -g 24 -bf 3 -sc_threshold 0 fixtures/thumbnail.mp4
ffmpeg -v error -y -display_rotation 90 -i fixtures/thumbnail.mp4 -c copy fixtures/thumbnail-rotated.mp4
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
scripts/thumbnail-track.sh fixtures/thumbnail.mp4 "$tmp/preview.mkv"
mv "$tmp/preview.mkv" fixtures/thumbnail-preview.mkv
ffmpeg -v error -y -i fixtures/thumbnail.mp4 -i fixtures/thumbnail-preview.mkv \
  -map 0:v -map 1:v -c copy fixtures/thumbnail-embedded.mkv
