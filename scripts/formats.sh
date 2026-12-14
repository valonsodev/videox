#!/usr/bin/env bash
# Run after fixture.sh for its ASS subtitles and chapter metadata.
set -euo pipefail
cd "$(dirname "$0")/../fixtures"
mkdir -p formats
cd formats
cp ../chapters.txt chapters_multi.txt
cat >> chapters_multi.txt <<'META'
[CHAPTER]
TIMEBASE=1/1000
START=4000
END=6000
title=Finale
META
ffmpeg -v error -y -f lavfi -i testsrc2=s=360x240:r=24:d=3 -vf setsar=32/27 \
  -c:v libx264 -preset ultrafast -g 24 anamorphic-16x9.mp4
ffmpeg -v error -y -display_rotation 90 -i ../thumbnail.mp4 -c copy rotated90.mp4
ffmpeg -v error -y -f lavfi -i testsrc2=s=640x360:r=24:d=6 \
  -f lavfi -i sine=sample_rate=48000:duration=6 -i ../test.ass -i chapters_multi.txt \
  -map 0:v -map 1:a -map 1:a -map 2:s -map 2:s -map_chapters 3 \
  -c:v libx264 -preset ultrafast -g 24 -c:a:0 ac3 -ac:a:0 6 -c:a:1 libopus -ac:a:1 2 \
  -c:s:0 ass -c:s:1 srt multitrack.mkv
