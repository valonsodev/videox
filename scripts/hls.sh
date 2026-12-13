#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p fixtures/hls
cd fixtures/hls
ffmpeg -v error -y -f lavfi -i testsrc2=s=640x360:r=24:d=12 -f lavfi -i sine=d=12 \
  -map 0:v -map 1:a -map 0:v -map 1:a -filter:v:0 scale=320:180 \
  -c:v libx264 -preset ultrafast -g 24 -sc_threshold 0 -b:v:0 250k -b:v:1 1M \
  -c:a aac -f hls -hls_time 1 -hls_list_size 0 -master_pl_name master.m3u8 \
  -var_stream_map "v:0,a:0 v:1,a:1" "variant%v.m3u8"

# Independent frames keep decoder recovery deterministic after one bad packet.
ffmpeg -v error -y -f lavfi -i testsrc2=s=160x90:r=10:d=2 -c:v mjpeg -threads 1 damaged.avi
read -r bytes offset < <(ffprobe -v error -show_entries packet=size,pos -of csv=p=0 damaged.avi | sed -n '6s/,/ /p')
dd if=/dev/zero of=damaged.avi bs=1 count="$bytes" seek="$offset" conv=notrunc
