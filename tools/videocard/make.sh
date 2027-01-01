#!/bin/sh
# Assemble the declaration ROM: make.sh OUT [MACII]
# Needs m68k-linux-gnu binutils and python3.
set -e
here=$(dirname "$0")
t=$(mktemp -d)
m68k-linux-gnu-as -m68020 --register-prefix-optional -o "$t/o" ${2:+--defsym $2=1} "$here/card.s"
m68k-linux-gnu-objcopy -O binary "$t/o" "$t/bin"
python3 - "$t/bin" "$1" ${2:+small} <<'P'
import struct, sys
# For a Macintosh II it also has to fit behind a screen of 1920 x 1080 with 16
# colours in the first megabyte of the slot.
SIZE = 11776 if sys.argv[3:] else 16384
code = open(sys.argv[1], 'rb').read()
assert len(code) <= SIZE - 20, len(code)
# Format block: directory offset, length, CRC, revision, format, test pattern,
# reserved, byte lanes.
rom = code.ljust(SIZE - 20, b'\0')
rom += struct.pack('>IIIBBIBB', (20 - SIZE) & 0xffffff, SIZE, 0, 1, 1, 0x5a932bc7, 0, 0x0f)
s = 0
for b in rom:
    s = ((s << 1 | s >> 31) + b) & 0xffffffff
rom = rom[:-12] + struct.pack('>I', s) + rom[-8:]
open(sys.argv[2], 'wb').write(rom)
P
rm -r "$t"
