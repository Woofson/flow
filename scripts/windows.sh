#!/usr/bin/env bash
# Runs cargo for Windows programs, on Linux.
#
#   FFMPEG_DIR=DIRECTORY scripts/windows.sh build --release -p flow-client
#
# DIRECTORY is an FFmpeg 9.1 build for Windows with `include`, `lib` and `bin`, such as
# `win64-lgpl-shared` from https://github.com/BtbN/FFmpeg-Builds. The client needs the
# files `avcodec-*.dll`, `avutil-*.dll` and `swresample-*.dll` from `bin` next to it.
# Also needs MinGW-w64 and libclang. Building only the host needs no FFmpeg.

set -euo pipefail

: "${FFMPEG_DIR:?set it to an FFmpeg build for Windows, see the top of this script}"
target=x86_64-pc-windows-gnu
headers="${MINGW_HEADERS:-/usr/x86_64-w64-mingw32/include}"
[[ -f "$headers/windows.h" ]] || { echo "no windows.h in $headers, set MINGW_HEADERS" >&2; exit 1; }
export FFMPEG_DIR
# Without a target of its own, bindgen would read the headers as for Linux. Rust cannot
# describe the types in the AMX headers, which FFmpeg does not use.
export BINDGEN_EXTRA_CLANG_ARGS="--target=x86_64-w64-mingw32 -isystem $headers \
-D__AMXINTRIN_H -D__AMX_FP16INTRIN_H -D__AMX_COMPLEXINTRIN_H"
command="${1:?usage: windows.sh CARGO_COMMAND [ARGUMENTS]}"
shift
exec cargo "$command" --target "$target" "$@"
