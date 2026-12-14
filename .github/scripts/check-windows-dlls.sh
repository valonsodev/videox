#!/usr/bin/env bash
# Preflight and failure diagnostics for Windows DLL resolution (STATUS_DLL_NOT_FOUND / 0xc0000135)
# in MSYS2 UCRT64 environments.
#
# Usage:
#   .github/scripts/check-windows-dlls.sh [--verbose] [binary.exe ...]
#
# When no binaries are passed, discovers compiled test executables from Cargo.
set -euo pipefail

cd "$(dirname "$0")/../.."

verbose=0
binaries=()
for arg in "$@"; do
  case "$arg" in
    --verbose) verbose=1 ;;
    *) binaries+=("$arg") ;;
  esac
done

echo "==> Windows MSYS2 / Rust environment"
echo "MSYSTEM=${MSYSTEM:-<unset>}"
echo "MINGW_PREFIX=${MINGW_PREFIX:-<unset>}"
echo "which cargo: $(command -v cargo || echo '<not found>')"
echo "which rustc: $(command -v rustc || echo '<not found>')"
rustc -vV || true
echo "POSIX PATH: $PATH"
if command -v cygpath >/dev/null 2>&1; then
  echo "Windows PATH: $(cygpath -wp "$PATH")"
fi

echo "==> Checking key runtime DLL directories"
for dir in /ucrt64/bin /c/Windows/System32; do
  if [[ -d $dir ]]; then
    echo "  present: $dir"
  else
    echo "  MISSING directory: $dir"
  fi
done

echo "==> Spot-checking expected native/system DLLs"
check_dll_glob() {
  local label=$1
  shift
  local found=()
  local pat
  for pat in "$@"; do
    # shellcheck disable=SC2206
    local matches=($pat)
    for m in "${matches[@]}"; do
      if [[ -e $m ]]; then
        found+=("$m")
      fi
    done
  done
  if (( ${#found[@]} > 0 )); then
    printf '  OK      %-20s -> %s\n' "$label" "${found[0]}"
  else
    printf '  ABSENT  %-20s\n' "$label"
  fi
}

shopt -s nullglob nocaseglob
check_dll_glob "avcodec"         /ucrt64/bin/avcodec-*.dll
check_dll_glob "avformat"        /ucrt64/bin/avformat-*.dll
check_dll_glob "avutil"          /ucrt64/bin/avutil-*.dll
check_dll_glob "avfilter"        /ucrt64/bin/avfilter-*.dll
check_dll_glob "swscale"         /ucrt64/bin/swscale-*.dll
check_dll_glob "swresample"      /ucrt64/bin/swresample-*.dll
check_dll_glob "libass"          /ucrt64/bin/libass-*.dll
check_dll_glob "libplacebo"      /ucrt64/bin/libplacebo-*.dll
check_dll_glob "vulkan-1"        /ucrt64/bin/vulkan-1.dll /c/Windows/System32/vulkan-1.dll
check_dll_glob "OpenCL"          /ucrt64/bin/OpenCL.dll /c/Windows/System32/OpenCL.dll
check_dll_glob "d3d11"           /c/Windows/System32/d3d11.dll
check_dll_glob "d3d12"           /c/Windows/System32/d3d12.dll
check_dll_glob "dxgi"            /c/Windows/System32/dxgi.dll
check_dll_glob "d3dcompiler_47"  /c/Windows/System32/d3dcompiler_47.dll
check_dll_glob "mfplat"          /c/Windows/System32/mfplat.dll
check_dll_glob "avrt"            /c/Windows/System32/avrt.dll
check_dll_glob "libwinpthread"   /ucrt64/bin/libwinpthread-*.dll
check_dll_glob "libgcc_s_seh"    /ucrt64/bin/libgcc_s_seh-*.dll
check_dll_glob "libstdc++"       /ucrt64/bin/libstdc++-*.dll
shopt -u nullglob nocaseglob

if (( ${#binaries[@]} == 0 )); then
  echo "==> Discovering compiled test executables"
  json_out=$(cargo test --locked --workspace --all-features --no-run --message-format=json)
  if command -v python3 >/dev/null 2>&1; then
    mapfile -t binaries < <(
      python3 -c '
import json, sys
seen = set()
for line in sys.stdin:
    line = line.strip()
    if not line.startswith("{"):
        continue
    msg = json.loads(line)
    if msg.get("reason") == "compiler-artifact" and msg.get("profile", {}).get("test"):
        exe = msg.get("executable")
        if exe and exe not in seen:
            seen.add(exe)
            print(exe)
' <<<"$json_out"
    )
  else
    # Fallback without python3: extract "executable":"..." entries from test artifacts.
    mapfile -t binaries < <(
      printf '%s\n' "$json_out" \
        | grep '"test":true' \
        | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' \
        | sed 's/\\\\/\\/g' \
        | sort -u
    )
  fi
fi

if (( ${#binaries[@]} == 0 )); then
  echo "warning: no test executables discovered to inspect" >&2
  exit 0
fi

# Windows virtual API-Set DLLs (resolved internally by the Windows loader via
# apisetschema.dll; ntldd/ldd commonly report them as "not found").
is_virtual_apiset() {
  local lower=${1,,}
  [[ $lower == api-ms-win-* || $lower == ext-ms-win-* ]]
}

locate_dll_on_disk() {
  local dll=$1
  find /ucrt64/bin /ucrt64/lib /usr/bin /c/Windows/System32 -maxdepth 2 -iname "$dll" 2>/dev/null | head -n 5 || true
}

missing_total=0

for raw_bin in "${binaries[@]}"; do
  bin=$raw_bin
  if command -v cygpath >/dev/null 2>&1; then
    bin=$(cygpath -u "$raw_bin")
  fi
  if [[ ! -f $bin ]]; then
    echo "warning: binary not found on disk: $raw_bin" >&2
    continue
  fi

  echo "==> Inspecting DLL dependencies: $bin"
  resolver_out=""
  resolver_name=""
  if command -v ntldd >/dev/null 2>&1; then
    resolver_name="ntldd -R"
    resolver_out=$(ntldd -R "$bin" 2>&1 || true)
  elif command -v ldd >/dev/null 2>&1; then
    resolver_name="ldd"
    resolver_out=$(ldd "$bin" 2>&1 || true)
  fi

  bin_missing=()
  if [[ -n $resolver_out ]]; then
    while IFS= read -r line; do
      if [[ $line == *"not found"* ]]; then
        dll=$(printf '%s\n' "$line" | awk '{print $1}')
        if ! is_virtual_apiset "$dll"; then
          bin_missing+=("$dll")
        fi
      fi
    done <<<"$resolver_out"
  fi

  if (( ${#bin_missing[@]} > 0 )); then
    mapfile -t unique_missing < <(printf '%s\n' "${bin_missing[@]}" | sort -u)
    echo "ERROR: unresolved DLL(s) for $bin (via $resolver_name):" >&2
    for dll in "${unique_missing[@]}"; do
      echo "  MISSING: $dll" >&2
      found_paths=$(locate_dll_on_disk "$dll")
      if [[ -n $found_paths ]]; then
        echo "    found on disk (check PATH order):" >&2
        printf '      %s\n' "$found_paths" >&2
      else
        echo "    not found under /ucrt64, /usr/bin or /c/Windows/System32" >&2
        echo "    hint: search MSYS2 package owner with: pacman -F $dll" >&2
      fi
    done
    missing_total=$((missing_total + ${#unique_missing[@]}))
  else
    echo "  OK: all non-API-set DLLs resolved (via ${resolver_name:-objdump})."
  fi

  if (( verbose == 1 || ${#bin_missing[@]} > 0 )); then
    if [[ -n $resolver_out ]]; then
      echo "--- Full $resolver_name output for $bin ---"
      printf '%s\n' "$resolver_out"
    fi
    if command -v objdump >/dev/null 2>&1; then
      echo "--- Direct PE DLL imports (objdump -p) for $bin ---"
      objdump -p "$bin" | grep -i 'DLL Name:' || true
    fi
  fi
done

if (( missing_total > 0 )); then
  echo "ERROR: detected $missing_total unresolved DLL reference(s). This causes STATUS_DLL_NOT_FOUND (0xc0000135)." >&2
  exit 1
fi

echo "Windows DLL preflight passed."
