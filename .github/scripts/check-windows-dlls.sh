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
  # Recursive DLL scans include optional Windows components. Let the
  # loader decide whether this binary can actually start.
  if ! "$bin" --list >/dev/null; then
    failed=1
    ntldd -R "$bin" | awk 'tolower($1) !~ /^(api|ext)-ms-/ && /not found/' || true
    objdump -p "$bin" | grep 'DLL Name:' || true
  elif [[ ${1:-} == --verbose ]]; then
    ntldd "$bin" || true
  fi
done <<<"$executables"
exit "$failed"
