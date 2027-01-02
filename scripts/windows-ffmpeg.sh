#!/usr/bin/env bash
# Builds the FFmpeg that Remote Client for Windows comes with, on Linux with MinGW-w64: only the
# decoder for HEVC, and nothing else inside. Prints the folder for FFMPEG_DIR.
#
#   scripts/windows-ffmpeg.sh [FOLDER]        (usually ~/.cache/flow-ffmpeg-small)
#
# FOLDER is for this script alone: new, empty, or from the last time.
#
# It needs curl, gcc, make, tar, xz and x86_64-w64-mingw32-gcc.
set -euo pipefail
to=${1:-$HOME/.cache/flow-ffmpeg-small}
# After a change, look for new notices in the files that are built: crates/licences/FFmpeg-parts.txt
# has those of 9.1. FFmpeg-windows.txt there names the version too.
ffmpeg=9.1
vulkan=1.4.360
nasm=2.16.03

ours=.made-by-windows-ffmpeg
if [ -d "$to" ] && [ ! -e "$to/$ours" ] && [ -n "$(ls -A "$to")" ]; then
    echo "$to has other things in it. Name a folder that is new or empty." >&2
    exit 1
fi
mkdir -p "$to/sources"
cd "$to"
touch "$ours"
to=$PWD
fetch() { # NAME ADDRESS SHA256
    [ -f "sources/$1" ] || curl -sSfL -o "sources/$1" "$2"
    echo "$3  sources/$1" | sha256sum --check --quiet
}
fetch ffmpeg.tar.xz "https://ffmpeg.org/releases/ffmpeg-$ffmpeg.tar.xz" \
    1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
fetch nasm.tar.xz "https://www.nasm.us/pub/nasm/releasebuilds/$nasm/nasm-$nasm.tar.xz" \
    1412a1c760bbd05db026b6c0d1657affd6631cd0a63cddb6f73cc6d4aa616148
fetch vulkan.tar.gz "https://github.com/KhronosGroup/Vulkan-Headers/archive/refs/tags/v$vulkan.tar.gz" \
    8f01247c7bbe3d1eb3fee60e19810b1503486b4342535d5e689d940b4d9414da

rm -rf work out
mkdir work
for file in ffmpeg.tar.xz nasm.tar.xz vulkan.tar.gz; do
    tar xf "sources/$file" -C work
done
# For the fast parts of the decoder. It stays in this folder.
(cd "work/nasm-$nasm" && ./configure && make -j"$(nproc)") > nasm.log 2>&1
export PATH="$to/work/nasm-$nasm:$PATH"
cd "work/ffmpeg-$ffmpeg"
{
    ./configure --prefix="$to/out" \
        --target-os=mingw32 --arch=x86_64 --enable-cross-compile \
        --cross-prefix=x86_64-w64-mingw32- \
        --disable-autodetect --disable-everything --disable-programs --disable-doc \
        --disable-avdevice --disable-avformat --disable-avfilter --disable-swscale \
        --disable-swresample --disable-network --disable-debug \
        --enable-shared --disable-static --enable-w32threads \
        --enable-vulkan --enable-decoder=hevc --enable-hwaccel=hevc_vulkan \
        --extra-cflags="-I$to/work/Vulkan-Headers-$vulkan/include" \
        --extra-ldflags=-static-libgcc
    make -j"$(nproc)"
    make install
} > "$to/ffmpeg.log" 2>&1 || { tail -20 "$to/ffmpeg.log" >&2; exit 1; }
grep -qx 'License: LGPL version 2.1 or later' "$to/ffmpeg.log"
cp COPYING.LGPLv2.1 "$to/out/LICENSE.txt"
rm -rf "$to/work"
echo "$to/out"
