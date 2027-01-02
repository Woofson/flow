#!/usr/bin/env bash
# Builds the programs for Windows, and makes the zip file with their installer.
# FFMPEG_DIR is the folder that scripts/windows-ffmpeg.sh prints.
set -euo pipefail
cd "$(dirname "$0")/.."
: "${FFMPEG_DIR:?}"
name="Remote-windows-prerelease-$(git describe --always --abbrev=7 --exclude="*" --dirty=-changed)"
built=target/x86_64-pc-windows-gnu/release
to=target/package-windows
rm -rf "$to"
mkdir -p "$to/$name/files"
# "About" says that nothing else is inside FFmpeg.
if grep -aq -- '--enable-lib' "$FFMPEG_DIR/bin/avcodec-63.dll"; then
    echo "this FFmpeg has other libraries inside, use scripts/windows-ffmpeg.sh" >&2
    exit 1
fi
# Here and not before, so that the programs are as new as the name of the zip file says.
scripts/windows.sh build --release -p flow-client -p flow-host
# Windows wants its own line ends.
for file in Install.cmd Uninstall.cmd README.txt; do
    sed 's/$/\r/' "packaging/windows/$file" > "$to/$name/$file"
done
for file in install.ps1 uninstall.ps1; do
    sed 's/$/\r/' "packaging/windows/$file" > "$to/$name/files/$file"
done
cp "$built"/remote-{client,host}.exe "$FFMPEG_DIR"/bin/{avcodec-63,avutil-61}.dll "$to/$name/files/"
cp LICENSE "$to/$name/files/LICENSE.txt"
for text in FFmpeg-windows FFmpeg-parts LGPL-2.1; do
    cat "crates/licences/$text.txt"
    printf '\n\n'
done | sed 's/$/\r/' > "$to/$name/files/FFmpeg-LICENSE.txt"
(cd "$to" && zip -qr "$name.zip" "$name")
sha256sum "$to/$name.zip"
