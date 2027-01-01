#!/bin/sh
# Save a Mac while it reads and writes a floppy, and while it starts from a hard
# disk, go on from the saved state, and check that it ends up exactly the same.
# Usage: scripts/state-test.sh ROM [HARD_DISK_IMAGE]   (opened read-only)
# FRIDGE_OPTIONS: more options for the command line.
# Needs m68k-linux-gnu binutils.
set -e
cd "$(dirname "$0")/.."
rom=$1
[ -f "$rom" ] || { echo "usage: $0 ROM [HARD_DISK_IMAGE]" >&2; exit 2; }
[ -x target/release/fridge68 ] || cargo build --release -q -p fridge-cli
t=$(mktemp -d)
trap 'rm -r "$t"' EXIT
case $(od -An -tx1 -N4 "$rom" | tr -d ' ') in
    4d1e* | 4d1f8172 | b2e362a8 | b306e171 | a49f9914) ram=1 ;;
    36b7fb6c) ram=5 ;;
    *) ram=8 ;;
esac
sh tools/bootdisk/make.sh floppy "$t/f.img" > /dev/null
run() { target/release/fridge68 --rom "$rom" $FRIDGE_OPTIONS --ram $ram --out "$t" "$@" 2> /dev/null; }
check() { # name, then how to start
    name=$1; shift
    for at in 7.3 16.1 27.7; do
        cp "$t/f.img" "$t/1.img"; cp "$t/f.img" "$t/2.img"
        end=$(echo "$at + 6" | bc)
        run $(echo "$@" | sed "s|@|$t/1.img|") --seconds $(echo "$end + 0.1" | bc) --do $at:save=a --do $end:save=b
        run $(echo "$@" | sed "s|@|$t/2.img|") --load "$t/a.state" --seconds $(echo "$end + 0.1" | bc) --do $end:save=c
        if cmp -s "$t/b.state" "$t/c.state"; then
            echo "$name: saved at $at s: ok ($(wc -c < "$t/a.state") bytes)"
        else
            echo "$name: saved at $at s: FAILED"; bad=1
        fi
    done
}
check floppy --write --floppy @
[ -z "$2" ] || check "hard disk" --hd "0=$2"
[ -z "$bad" ]
