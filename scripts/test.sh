#!/bin/sh
# Everything that can be tested without a ROM. Add --app on a Mac to build the
# app as well.
set -e
cd "$(dirname "$0")/.."
scripts/get-vectors.sh
cargo test --release
if [ "$1" = --app ]; then scripts/make-app.sh; fi
