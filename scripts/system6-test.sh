#!/bin/sh
# Format a blank hard disk with Apple HD SC Setup, install System 6.0.8 from
# the four 800K floppies, and start from the hard disk.
# Usage: scripts/system6-test.sh PLUS_ROM FLOPPY_FOLDER OUT_FOLDER
# (bring your own ROM and disks; never commit them). The mouse script only fits
# this exact set of disks. Look at the screenshots in OUT_FOLDER to judge.
set -e
cd "$(dirname "$0")/.."
[ $# = 3 ] || { echo "usage: $0 PLUS_ROM FLOPPY_FOLDER OUT_FOLDER" >&2; exit 2; }
rom=$1 disks=$2 out=$3
cargo build --release -q -p fridge-cli
mkdir -p "$out"
for d in "System Tools" "Utilities 1" "Utilities 2" "Printing Tools"; do
    cat "$disks/$d.img" > "$out/$d.img"
done
rm -f "$out/hd.img"
head -c 20971520 /dev/zero > "$out/hd.img"
mac() { target/release/fridge68 --rom "$rom" --ram 4 --out "$out" --hd "0=$out/hd.img" "$@"; }

# Open HD SC Setup, Initialize, Init, name the disk "fridge", Quit.
mac --write --floppy "$out/Utilities 1.img" --seconds 310 \
    --do 70:move=900,60 --do 86:click --do 86.3:click \
    --do 99:move=-544,112 --do 107:click --do 107.3:click \
    --do 120:move=-20,30 --do 122:click --do 126:move=364,158 --do 133:click \
    --do 250:key=3 --do 250.5:key=15 --do 251:key=34 --do 251.5:key=2 \
    --do 252:key=5 --do 252.5:key=14 --do 253.5:key=36 \
    --do 275:shot=1-formatted --do 276:key=36
# Open the Installer, OK, Install, and swap disks as it asks.
mac --write --floppy "$out/System Tools.img" --seconds 525 \
    --do 70:move=900,60 --do 86:click --do 86.3:click \
    --do 101:move=-330,96 --do 108:click --do 108.3:click \
    --do 150:key=36 --do 181:key=36 \
    --do "280:floppy=$out/Utilities 2.img" --do "320:floppy=$out/Utilities 1.img" \
    --do "420:floppy=$out/Printing Tools.img" --do "455:floppy=$out/System Tools.img" \
    --do 520:shot=2-installed
# Start from the hard disk and open About the Finder.
mac --seconds 85 --do 60:move=6,-16 --do 65:down --do 65.5:move=2,38 --do 67:up --do 80:shot=3-hard-disk
