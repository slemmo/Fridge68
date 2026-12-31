#!/bin/sh
# Fetch the CPU test vectors: SingleStepTests for the 68000 (MIT, about 180 MB)
# and m68k-test for the 68030 and 68882 (MIT, 6 MB).
set -e
cd "$(dirname "$0")/.."
get() {
    [ -d "vectors/$1/.git" ] && return
    mkdir -p "vectors/$1"
    git -C "vectors/$1" init -q
    git -C "vectors/$1" fetch -q --depth 1 "$2" "$3"
    git -C "vectors/$1" checkout -q FETCH_HEAD
}
get m68000 https://github.com/SingleStepTests/m68000 64b253116a3de04aaac4346c43680960dc9b67e5
get m68k-test https://github.com/pappadf/m68k-test 742624db500e4a4cd2eeae2c326444054574a48a
