#!/bin/sh
# Run the engine through its C interface, at real speed and unlimited.
# Usage: scripts/c-interface-test.sh PLUS_ROM SYSTEM_FLOPPY HARD_DISK_IMAGE
set -e
[ $# = 3 ] || { echo "usage: $0 PLUS_ROM SYSTEM_FLOPPY HARD_DISK_IMAGE" >&2; exit 2; }
cd "$(dirname "$0")/.."
cargo build --release -q -p fridge-ffi
t=$(mktemp -d)
trap 'rm -r "$t"' EXIT
cc -Wall -Wextra -Icrates/fridge-ffi/include -o "$t/smoke" crates/fridge-ffi/tests/smoke.c target/release/libfridge_ffi.a -lpthread -ldl -lm
"$t/smoke" "$1" "$3"
FRIDGE_PLUS_ROM=$1 FRIDGE_FLOPPY=$2 cargo test --release -q -p fridge-ffi -- --include-ignored --nocapture
