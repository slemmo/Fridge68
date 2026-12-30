#!/bin/sh
# Read and write a floppy and a SCSI disk through a Mac Plus ROM's own drivers.
# Usage: scripts/rom-disk-test.sh PLUS_ROM   (bring your own ROM; never commit it)
# Needs m68k-linux-gnu binutils and python3.
set -e
cd "$(dirname "$0")/.."
rom=$1
[ -f "$rom" ] || { echo "usage: $0 PLUS_ROM" >&2; exit 2; }
cargo build --release -q -p fridge-cli
t=$(mktemp -d)
trap 'rm -r "$t"' EXIT
for kind in floppy scsi; do
    sum=$(sh tools/bootdisk/make.sh $kind "$t/a.img" | sed 's/.* //')
    cp "$t/a.img" "$t/b.img"
    [ $kind = floppy ] && disk="--floppy $t/b.img" || disk="--hd 0=$t/b.img"
    out=$(target/release/fridge68 --rom "$rom" --ram 1 --write $disk --seconds 60 --peek c0000,18 | grep '^0c0000')
    python3 - $kind "$sum" "$t/a.img" "$t/b.img" "$out" <<'P'
import re, sys
kind, sum_, a, b, out = sys.argv[1:]
r = bytes(int(x, 16) for x in re.findall(r'\b[0-9a-f]{2}\b', out.split(':')[1]))
a, b = open(a, 'rb').read(), open(b, 'rb').read()
C = 32768
inv = bytes(x ^ 255 for x in a[-C:])
want = a[:-C] + inv if kind == 'floppy' else a[:-2 * C] + a[-C:] + inv
checks = {
    'finished': r[2:4] == b'\x60\x0d',
    'read all 25 chunks': r[:2] == b'\0\x19',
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
