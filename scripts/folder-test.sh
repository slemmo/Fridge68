#!/bin/sh
# Copy the System Folder from a hard disk to a folder drive with the Finder,
# and check on the host that all of it arrived.
# Usage: scripts/folder-test.sh ROM SYSTEM_6_HARD_DISK OUT_FOLDER
# The disk is one made by system6-test.sh; it is not changed. The mouse script
# only fits such a disk. Look at the screenshots in OUT_FOLDER too.
set -e
cd "$(dirname "$0")/.."
[ $# = 3 ] || { echo "usage: $0 ROM SYSTEM_6_HARD_DISK OUT_FOLDER" >&2; exit 2; }
rom=$1 out=$3
cargo build --release -q -p fridge-cli
mkdir -p "$out"
rm -rf "$out/Shared"
mkdir "$out/Shared"
echo hello > "$out/Shared/from the host.txt"
cp "$2" "$out/test-hd.img"
# The disk icons are at the right edge of the screen.
[ "$(wc -c < "$rom")" -gt 300000 ] && x=600 || x=472
target/release/fridge68 --rom "$rom" --ram 4 --out "$out" --write \
    --hd "0=$out/test-hd.img" --folder "3=$out/Shared" --seconds 180 \
    --do 70:shot=folder-1-desktop \
    --do 75:goto=$x,108 --do 84:click --do 84.2:click --do 88:shot=folder-2-shared \
    --do 90:goto=$x,56 --do 96:click --do 96.2:click --do 100:shot=folder-3-disk \
    --do 101:goto=110,108 --do 112:down --do 112.5:goto=$x,108 --do 122:up \
    --do 175:shot=folder-4-copied
n=$(ls "$out/Shared/System Folder" | grep -vc '^\._')
[ "$n" = 20 ] && echo "ok: all 20 files arrived" || { echo "FAILED: $n of 20 files arrived"; exit 1; }
