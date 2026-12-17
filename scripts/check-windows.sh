#!/usr/bin/env bash
# Type-checks the workspace for x86_64-pc-windows-msvc from macOS (or Linux).
#
# Why: `cfg(windows)` code is not compiled on other hosts, and cross-checking
# needs a few MSVC tools that are missing there. `ring` (TLS for IPP printers)
# compiles C for the target and archives it with `lib.exe`; tauri-build calls
# `llvm-rc` to compile the Windows resources. This script provides throwaway
# stand-ins for them in a temporary directory:
#   - stub `assert.h`, `string.h`, `stdlib.h` so clang can compile ring's C
#     for the MSVC target (clang ships the rest, e.g. `stdint.h`, `intrin.h`);
#   - a `lib.exe`-style archiver that forwards to `ar`;
#   - an `llvm-rc` that writes an empty resource file for every `/fo <path>`.
#
# It only type-checks: nothing is linked or run, and the stand-in outputs are
# never used for a real build. CI's Windows job (native MSVC) is
# authoritative.
#
# Usage: scripts/check-windows.sh [cargo clippy args]
#   No package selected (`-p`/`--package`): the whole workspace is checked.
#   Example: scripts/check-windows.sh -p oneosx-print-agent
# Needs: `rustup target add x86_64-pc-windows-msvc`, clang (Xcode on macOS), ar.
set -euo pipefail

target=x86_64-pc-windows-msvc
target_env=${target//-/_}

if [[ -f "$HOME/.cargo/env" ]]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

for tool in cargo clang ar; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "check-windows: '$tool' not found in PATH" >&2
    exit 1
  fi
done

shim=$(mktemp -d "${TMPDIR:-/tmp}/oneosx-winshim.XXXXXX")
trap 'rm -rf "$shim"' EXIT
mkdir -p "$shim/include" "$shim/bin"

cat >"$shim/include/assert.h" <<'EOF'
#pragma once
#define assert(x) ((void)0)
EOF

cat >"$shim/include/string.h" <<'EOF'
#pragma once
#include <stddef.h>
void *memcpy(void *, const void *, size_t);
void *memmove(void *, const void *, size_t);
void *memset(void *, int, size_t);
int memcmp(const void *, const void *, size_t);
EOF

cat >"$shim/include/stdlib.h" <<'EOF'
#pragma once
#include <stddef.h>
void abort(void);
unsigned short _byteswap_ushort(unsigned short);
unsigned long _byteswap_ulong(unsigned long);
unsigned __int64 _byteswap_uint64(unsigned __int64);
EOF

# cc-rs calls the MSVC archiver as `lib -out:<lib> -nologo [<lib>] <objs...>`
# (the existing library is repeated when appending).
cat >"$shim/bin/lib.exe" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
out=""
inputs=()
for arg in "$@"; do
  case "$arg" in
    -out:* | /out:* | -OUT:* | /OUT:*) out="${arg#*:}" ;;
    -nologo | /nologo | -NOLOGO | /NOLOGO) ;;
    *) inputs+=("$arg") ;;
  esac
done
if [[ -z "$out" ]]; then
  echo "lib.exe shim: missing -out:<library>" >&2
  exit 1
fi
objects=()
for input in "${inputs[@]+"${inputs[@]}"}"; do
  if [[ "$input" != "$out" ]]; then
    objects+=("$input")
  fi
done
exec ar crs "$out" "${objects[@]+"${objects[@]}"}"
EOF

cat >"$shim/bin/llvm-rc" <<'EOF'
#!/bin/sh
out=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "/fo" ] || [ "$prev" = "-fo" ]; then
    out="$arg"
  fi
  case "$arg" in
    /fo=* | -fo=*) out="${arg#*=}" ;;
  esac
  prev="$arg"
done
if [ -n "$out" ]; then
  : >"$out"
fi
exit 0
EOF

chmod +x "$shim/bin/lib.exe" "$shim/bin/llvm-rc"

export PATH="$shim/bin:$PATH"
export "CC_${target_env}=${CC_x86_64_pc_windows_msvc:-clang}"
export "AR_${target_env}=$shim/bin/lib.exe"
export "CFLAGS_${target_env}=-I$shim/include ${CFLAGS_x86_64_pc_windows_msvc:-}"

scope=(--workspace)
for arg in "$@"; do
  case "$arg" in
    -p | -p* | --package | --package=*) scope=() ;;
  esac
done

cd "$(dirname "$0")/.."
cargo clippy "${scope[@]+"${scope[@]}"}" --all-targets --target "$target" "$@" -- -D warnings
