#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target benchmarks
cuda=${CUDA_PATH:-/opt/cuda}/targets/x86_64-linux
cc -std=c11 -shared -fPIC -I"$cuda/include" -L"$cuda/lib" -Wl,-rpath,"$cuda/lib" scripts/cuda-trace.c -lcupti -o target/cuda-trace.so
cargo build -p wgpu-video-wgpu --features wgpu30 --example probe30
CUDA_INJECTION64_PATH="$PWD/target/cuda-trace.so" target/debug/examples/probe30 fixtures/main10.mkv 2>target/cuda.log
grep '^cupti,' target/cuda.log >benchmarks/cuda.csv
cat benchmarks/cuda.csv
grep -q '^cupti,device-array,' benchmarks/cuda.csv
grep -q '^cupti,dropped,0,' benchmarks/cuda.csv
if grep -Eq 'host|unknown' benchmarks/cuda.csv; then exit 1; fi
