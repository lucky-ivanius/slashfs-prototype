#!/bin/sh
# Builds slashfs-ffi for Apple Silicon as an XCFramework and regenerates its Swift bindings,
# so the app links the current Rust code. Run it from anywhere, before `xcodegen generate`
# and after every Rust change.
#
# Writes, both ignored by git:
#   SlashfsKit/Frameworks/SlashfsFFI.xcframework   the static library and its C header
#   SlashfsKit/Sources/SlashfsFFI/slashfs_ffi.swift the Swift bindings
set -eu

app="$(cd "$(dirname "$0")/.." && pwd)"
root="$(cd "$app/../.." && pwd)"
kit="$app/SlashfsKit"
target=aarch64-apple-darwin
lib="$root/target/$target/release/libslashfs_ffi.a"

# The app runs on macOS 14 and later, so the C code that crates such as aws-lc-sys compile
# must too; left alone, it targets the SDK's macOS. Rust's own code already targets 11.0.
# MACOSX_DEPLOYMENT_TARGET would do both, but it also changes how the host's proc-macros
# link, and Xcode 27's linker then writes dylibs that dyld refuses to load.
export CFLAGS_aarch64_apple_darwin="-mmacosx-version-min=14.0"
cd "$root"
cargo build --locked --release -p slashfs-ffi --target "$target"

generated="$(mktemp -d)"
trap 'rm -rf "$generated"' EXIT
cargo run --locked --quiet -p slashfs-ffi --features bindgen --bin uniffi-bindgen -- \
    generate --library "$lib" --language swift --out-dir "$generated"

# An XCFramework's headers folder needs its module map under this name.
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
