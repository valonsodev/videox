#!/usr/bin/env bash
# Synthetic test media, with a styled, moving subtitle and attached font.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p fixtures
font=${FONT:-$(fc-match -f '%{file}' 'DejaVu Sans')}
cat >fixtures/test.ass <<'ASS'
[Script Info]
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,DejaVu Sans,58,&H00FFFFFF,&H0000FFFF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,3,2,2,40,40,64,1
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\move(600,930,1320,930)\fad(100,200)}GPU {\c&H44DDFF&}playback
Dialogue: 0,0:00:02.00,0:00:06.00,Default,,0,0,0,,{\b1}Main 10{\b0} • embedded font
ASS
cat >fixtures/chapters.txt <<'META'
;FFMETADATA1
[CHAPTER]
TIMEBASE=1/1000
START=0
END=2000
title=Intro
[CHAPTER]
TIMEBASE=1/1000
START=2000
END=4000
title=Details
META
codec=(-c:v libx265 -preset ultrafast -x265-params pools=6)
if [[ ${NVENC:-0} == 1 ]]; then codec=(-c:v hevc_nvenc -preset p2); fi
ffmpeg -v error -y -f lavfi -i "testsrc2=size=${SIZE:-3840x2160}:rate=${FPS:-24}:duration=${SECONDS_VIDEO:-6},format=yuv420p10le" \
 -f lavfi -i "sine=frequency=440:duration=${SECONDS_VIDEO:-6}" -i fixtures/test.ass -i fixtures/chapters.txt \
 -map 0:v -map 1:a -map 2:s -map_chapters 3 "${codec[@]}" -profile:v main10 -g 48 -c:a aac -c:s ass \
 -color_primaries bt709 -color_trc bt709 -colorspace bt709 \
 -attach "$font" -metadata:s:t mimetype=application/x-truetype-font "${OUTPUT:-fixtures/main10.mkv}"
scripts/thumbnails.sh
