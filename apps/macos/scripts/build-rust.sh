#!/bin/sh
# Builds slashfs-ffi as an XCFramework and regenerates its Swift bindings under SlashfsKit/.
# Run it from anywhere, after every Rust change and before `xcodegen generate`
set -eu

app="$(cd "$(dirname "$0")/.." && pwd)"
root="$(cd "$app/../.." && pwd)"
kit="$app/SlashfsKit"
target=aarch64-apple-darwin
lib="$root/target/$target/release/libslashfs_ffi.a"

export CFLAGS_aarch64_apple_darwin="-mmacosx-version-min=14.0"
cd "$root"
cargo build --locked --release -p slashfs-ffi --target "$target"

generated="$(mktemp -d)"
trap 'rm -rf "$generated"' EXIT
cargo run --locked --quiet -p slashfs-ffi --features bindgen --bin uniffi-bindgen -- \
    generate --library "$lib" --language swift --out-dir "$generated"

mkdir "$generated/headers"
mv "$generated/slashfs_ffiFFI.h" "$generated/headers/"
mv "$generated/slashfs_ffiFFI.modulemap" "$generated/headers/module.modulemap"

rm -rf "$kit/Frameworks/SlashfsFFI.xcframework"
mkdir -p "$kit/Frameworks" "$kit/Sources/SlashfsFFI"
xcodebuild -create-xcframework \
    -library "$lib" \
    -headers "$generated/headers" \
    -output "$kit/Frameworks/SlashfsFFI.xcframework" >/dev/null
cp "$generated/slashfs_ffi.swift" "$kit/Sources/SlashfsFFI/slashfs_ffi.swift"

echo "build-rust.sh: wrote SlashfsFFI.xcframework and slashfs_ffi.swift in $kit"
