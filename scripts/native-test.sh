#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
cc -std=c11 -O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all scripts/native-test.c \
  $(pkg-config --cflags --libs libavformat libavcodec libavutil libavfilter libswresample libswscale libplacebo libass vulkan) \
  -ldl -lpthread -lm -o target/native-test
target/native-test
