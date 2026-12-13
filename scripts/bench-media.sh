#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
for fps in 24 60; do
  clip=fixtures/short-$fps.mkv
  if [[ ! -s $clip ]]; then FPS=$fps OUTPUT=$clip scripts/fixture.sh; fi
  ffmpeg -y -v error -i "$clip" -map 0:v -c copy -map_chapters -1 fixtures/loop.mkv
  sed 's/1:00:00.00/0:02:02.00/;s/0:00:06.00/0:02:02.00/' fixtures/test.ass >fixtures/long.ass
  ffmpeg -y -v error -stream_loop 20 -i fixtures/loop.mkv -f lavfi -i sine=frequency=440:duration=122 \
    -i fixtures/long.ass -map 0:v -map 1:a -map 2:s -c copy -c:a aac -t 122 \
    -attach "$(fc-match -f '%{file}' 'DejaVu Sans')" -metadata:s:t mimetype=application/x-truetype-font fixtures/bench-$fps.mkv
  ffprobe -loglevel error -count_packets -show_entries stream=codec_type,nb_read_packets fixtures/bench-$fps.mkv
done
