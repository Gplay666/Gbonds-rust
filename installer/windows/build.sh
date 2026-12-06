#!/usr/bin/env bash
# Builds the Windows installer from Linux or WSL.
#
# Requirements: rustup target x86_64-pc-windows-gnu, x86_64-w64-mingw32-gcc,
# 7z, unzip, curl, makensis.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TARGET="${TARGET:-x86_64-pc-windows-gnu}"
DIST="$ROOT/dist/windows"
CACHE="$DIST/cache"
STAGE="$DIST/stage"
CARGO_VERSION="$(awk -F'"' '/^version = / {print $2; exit}' "$ROOT/Cargo.toml")"
VERSION="${VERSION:-$CARGO_VERSION}"
if [[ "$VERSION" != "$CARGO_VERSION" ]]; then
    echo "error: VERSION=$VERSION does not match Cargo.toml ($CARGO_VERSION)." >&2
    echo "Bump the version in Cargo.toml before building a release." >&2
    exit 1
fi
IFS=. read -r MAJOR MINOR PATCH <<<"${VERSION%%-*}"
VI_VERSION="$MAJOR.$MINOR.$PATCH.0"
OUTFILE="$DIST/gbonds-$VERSION-setup.exe"

MPV_URL="https://github.com/shinchiro/mpv-winbuild-cmake/releases/download/20261204/mpv-x86_64-20261204-git-97f1d50712.7z"
MPV_SHA256="6c80424a11a5efd1f08b2a444af4111eec2d480ee5eef0992c2103d5058a9325"
FFMPEG_URL="https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.1-essentials_build.zip"
FFMPEG_SHA256="b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd"

fetch() {
    local url="$1" checksum="$2" output="$3"
    if [[ ! -f "$output" ]]; then
        echo "Downloading $(basename "$output")"
        curl -fL --retry 3 --progress-bar -o "$output.part" "$url"
        mv "$output.part" "$output"
    fi
    echo "$checksum  $output" | sha256sum -c -
}

if ! rustup target list --installed | grep -qx "$TARGET"; then
    rustup target add "$TARGET"
fi

mkdir -p "$CACHE" "$STAGE/licenses"
fetch "$MPV_URL" "$MPV_SHA256" "$CACHE/mpv.7z"
fetch "$FFMPEG_URL" "$FFMPEG_SHA256" "$CACHE/ffmpeg.zip"

echo "Building gbonds $VERSION for $TARGET"
cargo build --manifest-path "$ROOT/Cargo.toml" --release --locked --target "$TARGET"

EXE="$ROOT/target/$TARGET/release/gbonds.exe"
test -f "$EXE"

rm -rf "$STAGE"
mkdir -p "$STAGE/licenses"
cp "$EXE" "$STAGE/gbonds.exe"
7z e -y -o"$STAGE" "$CACHE/mpv.7z" mpv.exe d3dcompiler_43.dll >/dev/null
unzip -j -o "$CACHE/ffmpeg.zip" "*/bin/ffmpeg.exe" "*/bin/ffprobe.exe" "*/LICENSE" -d "$STAGE" >/dev/null
mv "$STAGE/LICENSE" "$STAGE/licenses/FFmpeg-LICENSE.txt"

cp "$ROOT/installer/windows/gbonds.ico" "$STAGE/gbonds.ico"
cp "$ROOT/installer/windows/pin-taskbar.ps1" "$STAGE/pin-taskbar.ps1"
cp "$ROOT/installer/windows/THIRD-PARTY.md" "$STAGE/THIRD-PARTY.md"
cp "$ROOT/LICENSE" "$STAGE/LICENSE"
cp "$ROOT/installer/windows/licenses/"*.txt "$STAGE/licenses/"

echo "Building installer $OUTFILE"
makensis -V2 \
    -DVERSION="$VERSION" \
    -DVI_VERSION="$VI_VERSION" \
    -DSTAGE_DIR="$STAGE" \
    -DOUTFILE="$OUTFILE" \
    "$ROOT/installer/windows/gbonds.nsi"

ls -lh "$OUTFILE"
