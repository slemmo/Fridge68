#!/bin/sh
# Build test disks: make.sh floppy|hd-floppy|scsi OUT
# Needs python3, and m68k-linux-gnu binutils if our code for the disks has changed:
# without them, it uses what was assembled last, the .bin files here.
set -e
here=$(dirname "$0")
t=$(mktemp -d)
src=boot; [ "$1" = scsi ] && src=scsi
size=819200; [ "$1" = hd-floppy ] && size=1474560
if command -v m68k-linux-gnu-as > /dev/null; then
    m68k-linux-gnu-as -m68000 --register-prefix-optional --defsym SIZE=$size -o "$t/o" "$here/$src.s"
    m68k-linux-gnu-objcopy -O binary "$t/o" "$t/bin"
    cmp -s "$t/bin" "$here/$1.bin" || cp "$t/bin" "$here/$1.bin"
else
    cp "$here/$1.bin" "$t/bin"
fi
python3 - "$1" "$t/bin" "$2" $size <<'P'
import random, struct, sys
kind, code, out = sys.argv[1], open(sys.argv[2], 'rb').read(), sys.argv[3]
SIZE = int(sys.argv[4])
if kind == 'scsi':
    assert len(code) % 512 == 0
    ddm = struct.pack('>2sHIHHIH', b'ER', 512, SIZE // 512, 1, 1, 0, 1)
    ddm += struct.pack('>IHH', 64, len(code) // 512, 1)
    # Inside Macintosh volume IV partition map
    pmap = struct.pack('>2sII4s', b'TS', 96, 1504, b'TFS1')
    head = ddm.ljust(512, b'\0') + pmap.ljust(512, b'\0')
    head = head.ljust(64 * 512, b'\0') + code
else:
    assert len(code) == 1024
    head = code
disk = head + random.Random(68).randbytes(SIZE - len(head))
open(out, 'wb').write(disk)
s = 0
for i in range(0, SIZE, 4):
    s = s + int.from_bytes(disk[i:i+4], 'big') & 0xffffffff
    s = (s << 1 | s >> 31) & 0xffffffff
print('checksum %08x' % s)
P
rm -r "$t"
