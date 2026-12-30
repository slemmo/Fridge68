#!/bin/sh
# Build Fridge68.app into build/. Needs macOS 13 or later, Rust, and Xcode or
# its command line tools.
set -e
cd "$(dirname "$0")/.."
export MACOSX_DEPLOYMENT_TARGET=13.0
cargo build --release -p fridge-ffi
# Call the compiler directly: SwiftPM breaks when updates of the command line
# tools leave old files behind. SWIFTFLAGS can hold extra options.
bin=app/.build/direct
mkdir -p "$bin"
swiftc -O -wmo -swift-version 5 -target "$(uname -m)-apple-macosx$MACOSX_DEPLOYMENT_TARGET" \
    -module-name Fridge68 -module-cache-path app/.build/cache $SWIFTFLAGS \
    -I app/Sources/CFridge/include app/Sources/Fridge68/*.swift \
    -L target/release -lfridge_ffi -o "$bin/Fridge68"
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
