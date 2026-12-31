#!/bin/sh
# Assemble driver.s into driver.bin. Needs m68k-linux-gnu binutils.
set -e
cd "$(dirname "$0")"
t=$(mktemp -d)
trap 'rm -r "$t"' EXIT
m68k-linux-gnu-as -m68000 --register-prefix-optional -o "$t/o" driver.s
m68k-linux-gnu-ld -Ttext 0 -e 0 --oformat binary -o driver.bin "$t/o"
chmod 644 driver.bin
