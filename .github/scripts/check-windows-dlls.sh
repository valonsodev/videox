#!/usr/bin/env bash
# Resolve the same test executables that Cargo will run in MSYS2 UCRT64.
set -euo pipefail
cd "$(dirname "$0")/../.."
echo "MSYSTEM=${MSYSTEM:-unknown} PATH=$PATH"
rustc -vV
artifacts=$(cargo test --locked --workspace --all-features --no-run --message-format=json-render-diagnostics)
executables=$(python -c '
import json, sys
for line in sys.stdin:
    obj = json.loads(line)
    if obj.get("profile", {}).get("test") and obj.get("executable"):
        print(obj["executable"])
' <<<"$artifacts")
[[ -n $executables ]] || { echo "No test binaries found" >&2; exit 1; }
failed=0
while IFS= read -r exe; do
  bin=$(cygpath -u "${exe%$'\r'}")
  echo "Checking $bin"
  if ! imports=$(ntldd -R "$bin" 2>&1); then
    echo "$imports" >&2
    objdump -p "$bin" | grep 'DLL Name:' || true
    failed=1
    continue
  fi
  # The Windows loader resolves virtual API set names without a file on disk.
  missing=$(awk 'tolower($1) !~ /^(api-ms-win-|ext-ms-win-)/ && /not found/ {print $1}' <<<"$imports" | sort -u)
  if [[ -n $missing ]]; then
    echo "Missing DLLs for $bin (check PATH and pacman -F)" >&2
    echo "$missing" >&2
    failed=1
  fi
  if [[ ${1:-} == --verbose ]]; then
    echo "$imports"
  fi
done <<<"$executables"
exit "$failed"
