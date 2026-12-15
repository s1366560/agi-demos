#!/usr/bin/env bash
# Reproducibly compile upstream quickjs-ng v0.18.0 + ptc_guest.c into
# crates/ptc-wasm/assets/quickjs-ng-ptc.wasm.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT_WASM="$SCRIPT_DIR/../assets/quickjs-ng-ptc.wasm"
QUICKJS_TAG="v0.18.0"
WASI_SDK_TAG="wasi-sdk-24"
WASI_SDK_VER="24.0"
CACHE_DIR="${PTC_WASM_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/agistack-ptc-wasm}"

CLANG="${CLANG:-/opt/homebrew/opt/llvm/bin/clang}"
if [ ! -x "$CLANG" ]; then
  CLANG="$(command -v clang)"
fi

RUST_LLD="${WASM_LD:-}"
if [ -z "$RUST_LLD" ]; then
  if [ -x "/opt/homebrew/opt/llvm/bin/wasm-ld" ]; then
    RUST_LLD="/opt/homebrew/opt/llvm/bin/wasm-ld"
  else
    RUST_LLD="$(find "$HOME/.rustup/toolchains" -name rust-lld -type f 2>/dev/null | head -n 1)"
  fi
fi
if [ -z "$RUST_LLD" ] || [ ! -x "$RUST_LLD" ]; then
  echo "ERROR: wasm-ld / rust-lld not found" >&2
  exit 1
fi

mkdir -p "$CACHE_DIR"
QJS_TGZ="$CACHE_DIR/quickjs-ng-${QUICKJS_TAG}.tar.gz"
SYSROOT_TGZ="$CACHE_DIR/wasi-sysroot-${WASI_SDK_VER}.tar.gz"
BUILTINS_TGZ="$CACHE_DIR/libclang_rt.builtins-wasm32-wasi-${WASI_SDK_VER}.tar.gz"

if [ ! -f "$QJS_TGZ" ]; then
  echo "==> Downloading quickjs-ng ${QUICKJS_TAG}..."
  curl -fsSL "https://github.com/quickjs-ng/quickjs/archive/refs/tags/${QUICKJS_TAG}.tar.gz" -o "$QJS_TGZ.part"
  mv "$QJS_TGZ.part" "$QJS_TGZ"
fi
if [ ! -f "$SYSROOT_TGZ" ]; then
  echo "==> Downloading wasi-sysroot ${WASI_SDK_VER}..."
  curl -fsSL "https://github.com/WebAssembly/wasi-sdk/releases/download/${WASI_SDK_TAG}/wasi-sysroot-${WASI_SDK_VER}.tar.gz" -o "$SYSROOT_TGZ.part"
  mv "$SYSROOT_TGZ.part" "$SYSROOT_TGZ"
fi
if [ ! -f "$BUILTINS_TGZ" ]; then
  echo "==> Downloading libclang_rt.builtins ${WASI_SDK_VER}..."
  curl -fsSL "https://github.com/WebAssembly/wasi-sdk/releases/download/${WASI_SDK_TAG}/libclang_rt.builtins-wasm32-wasi-${WASI_SDK_VER}.tar.gz" -o "$BUILTINS_TGZ.part"
  mv "$BUILTINS_TGZ.part" "$BUILTINS_TGZ"
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ptc-build.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

tar -xzf "$QJS_TGZ" -C "$WORK"
tar -xzf "$SYSROOT_TGZ" -C "$WORK"
tar -xzf "$BUILTINS_TGZ" -C "$WORK"

QJS_DIR="$(find "$WORK" -mindepth 1 -maxdepth 2 -name 'quickjs.c' -exec dirname {} \; | head -n 1)"
SYSROOT_DIR="$(find "$WORK" -mindepth 1 -maxdepth 2 -type d -name 'wasi-sysroot*' | head -n 1)"
TRIPLE_NAME="wasm32-wasip1"
INCLUDE_DIR="$SYSROOT_DIR/include/${TRIPLE_NAME}"
SYSROOT_LIBDIR="$SYSROOT_DIR/lib/${TRIPLE_NAME}"
CRT1_REACTOR="$SYSROOT_LIBDIR/crt1-reactor.o"
BUILTINS_LIB="$(find "$WORK" -name 'libclang_rt.builtins-wasm32.a' | head -n 1)"

if [ -z "$QJS_DIR" ] || [ ! -f "$INCLUDE_DIR/stdlib.h" ] || [ ! -f "$CRT1_REACTOR" ] || [ -z "$BUILTINS_LIB" ]; then
  echo "ERROR: failed to locate extracted artifacts" >&2
  echo "  QJS_DIR=$QJS_DIR" >&2
  echo "  SYSROOT_DIR=$SYSROOT_DIR" >&2
  echo "  INCLUDE_DIR=$INCLUDE_DIR" >&2
  echo "  CRT1_REACTOR=$CRT1_REACTOR" >&2
  echo "  BUILTINS_LIB=$BUILTINS_LIB" >&2
  exit 1
fi

echo "==> Sysroot=$SYSROOT_DIR triple=$TRIPLE_NAME include=$INCLUDE_DIR"

CFLAGS=(
  "--target=${TRIPLE_NAME}"
  "--sysroot=$SYSROOT_DIR"
  -isystem "$INCLUDE_DIR"
  -Os
  "-ffile-prefix-map=$WORK=."
  "-ffile-prefix-map=$SCRIPT_DIR=."
  -ffunction-sections
  -fdata-sections
  -fno-exceptions
  -D_GNU_SOURCE
  -D_WASI_EMULATED_SIGNAL
  -D_WASI_EMULATED_PROCESS_CLOCKS
  -DCONFIG_VERSION=\"${QUICKJS_TAG}\"
  -DEMSCRIPTEN=0
  -I"$QJS_DIR"
)

echo "==> Compiling quickjs-ng C core (${TRIPLE_NAME})..."
OBJ_DIR="$WORK/obj"
mkdir -p "$OBJ_DIR"
for src in quickjs.c dtoa.c libregexp.c libunicode.c cutils.c; do
  if [ -f "$QJS_DIR/$src" ]; then
    "$CLANG" "${CFLAGS[@]}" -c "$QJS_DIR/$src" -o "$OBJ_DIR/${src%.c}.o"
  fi
done
"$CLANG" "${CFLAGS[@]}" -c "$SCRIPT_DIR/ptc_guest.c" -o "$OBJ_DIR/ptc_guest.o"

echo "==> Linking quickjs-ng-ptc.wasm reactor..."
mkdir -p "$(dirname "$OUT_WASM")"
LD_CMD=("$RUST_LLD")
if [ "$(basename "$RUST_LLD")" != "wasm-ld" ]; then
  LD_CMD+=(-flavor wasm)
fi
"${LD_CMD[@]}" \
  --no-entry \
  --export=_initialize \
  --export=ptc_alloc \
  --export=ptc_free \
  --export=ptc_eval \
  --export-memory \
  --strip-all \
  --gc-sections \
  -z stack-size=524288 \
  "$CRT1_REACTOR" \
  "$OBJ_DIR"/*.o \
  -L"$SYSROOT_LIBDIR" \
  -lc -lm -lwasi-emulated-signal -lwasi-emulated-process-clocks \
  "$BUILTINS_LIB" \
  -o "$OUT_WASM"

ls -lh "$OUT_WASM"
echo "==> Built $OUT_WASM successfully"
