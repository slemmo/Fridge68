#!/bin/sh
# Read and write a floppy and a SCSI disk through a ROM's own drivers.
# Usage: scripts/rom-disk-test.sh ROM [ACCELERATE [DRIVES]]   (bring your own ROM; never commit it)
# FRIDGE_OPTIONS: more options for the command line.
# Needs python3.
set -e
cd "$(dirname "$0")/.."
rom=$1
[ -f "$rom" ] || { echo "usage: $0 ROM [ACCELERATE [DRIVES]]" >&2; exit 2; }
cargo build --release -q -p fridge-cli
t=$(mktemp -d)
trap 'rm -r "$t"' EXIT
# Megabytes of memory, and the drives this Mac has.
case $(od -An -tx1 -N4 "$rom" | tr -d ' ') in
    4d1e* | 4d1f8172 | b2e362a8) ram=1 kinds="floppy scsi" ;;
    b306e171 | a49f9914) ram=1 kinds="floppy hd-floppy scsi" ;;
    9779d2c4 | 97851db6) ram=8 kinds="floppy scsi" ;; # Macintosh II
    36b7fb6c) ram=5 kinds="floppy hd-floppy scsi" ;;
    *) ram=8 kinds="floppy hd-floppy scsi" ;;
esac
for kind in $kinds; do
    case " ${3:-$kinds} " in *" $kind "*) ;; *) continue ;; esac
    sum=$(sh tools/bootdisk/make.sh $kind "$t/a.img" | sed 's/.* //')
    cp "$t/a.img" "$t/b.img"
    seconds=60; [ $kind = hd-floppy ] && seconds=100
    # The 840AV takes two turns and a half for each side of an 800K track.
    case $(od -An -tx1 -N4 "$rom" | tr -d ' ') in 5bf10fd1) seconds=180 ;; esac
    [ $kind = scsi ] && disk="--hd 0=$t/b.img" || disk="--floppy $t/b.img"
    out=$(target/release/fridge68 --rom "$rom" $FRIDGE_OPTIONS --ram $ram --accelerate ${2:-1} --write $disk --seconds $seconds --peek c0000,18 | grep '^0c0000')
    python3 - $kind "$sum" "$t/a.img" "$t/b.img" "$out" <<'P'
import re, sys
kind, sum_, a, b, out = sys.argv[1:]
r = bytes(int(x, 16) for x in re.findall(r'\b[0-9a-f]{2}\b', out.split(':')[1]))
a, b = open(a, 'rb').read(), open(b, 'rb').read()
C = 32768
inv = bytes(x ^ 255 for x in a[-C:])
want = a[:-C] + inv if kind != 'scsi' else a[:-2 * C] + a[-C:] + inv
checks = {
    'finished': r[2:4] == b'\x60\x0d',
    'read all chunks': int.from_bytes(r[:2], 'big') == len(a) // C,
    'no driver errors': r[4:8] == bytes(4) and r[12:16] == bytes(4),
    'checksum': r[8:12].hex() == sum_,
    'read back what was written': r[20] == 0xff,
    'image on the host': b == want,
}
for name, ok in checks.items():
    print(f'{kind}: {name}: {"ok" if ok else "FAILED"}')
sys.exit(not all(checks.values()))
P
done
