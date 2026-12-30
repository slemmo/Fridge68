#!/bin/sh
# Build Fridge68.app into build/. Needs macOS 13 or later, Rust, and Xcode or
# its command line tools.
set -e
cd "$(dirname "$0")/.."
root=$PWD
export MACOSX_DEPLOYMENT_TARGET=13.0
cargo build --release -p fridge-ffi
# SwiftPM does not notice a changed engine, so always link again.
rm -f app/.build/release/Fridge68
swift build --package-path app -c release -Xlinker "-L$root/target/release"
bin=$(swift build --package-path app -c release --show-bin-path)
app=build/Fridge68.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin/Fridge68" "$app/Contents/MacOS/"
cp app/Resources/Info.plist "$app/Contents/"
set=$(mktemp -d)/AppIcon.iconset
mkdir "$set"
for s in 16 32 128 256 512; do
    sips -z $s $s app/Resources/icon.png --out "$set/icon_${s}x$s.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) app/Resources/icon.png --out "$set/icon_${s}x$s@2x.png" >/dev/null
done
iconutil -c icns -o "$app/Contents/Resources/AppIcon.icns" "$set"
codesign --force --sign - "$app"
echo "Built $app"
