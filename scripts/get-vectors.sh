#!/bin/sh
# Fetch the SingleStepTests 68000 vectors (MIT, about 180 MB) to vectors/m68000.
set -e
cd "$(dirname "$0")/.."
rev=64b253116a3de04aaac4346c43680960dc9b67e5
[ -d vectors/m68000/v1 ] && exit 0
mkdir -p vectors/m68000
cd vectors/m68000
git init -q
git fetch -q --depth 1 https://github.com/SingleStepTests/m68000 $rev
git checkout -q FETCH_HEAD
