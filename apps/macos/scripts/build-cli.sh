#!/bin/sh
# Xcode build phase: builds the CLI from this checkout with Cargo and puts it in the App
# bundle next to the App's executable, at slashfs.app/Contents/MacOS/slashfs (ADR-0013).
set -eu

# Xcode runs build phases with a short PATH, without rustup's or Homebrew's folders.
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

repo="$SRCROOT/../.."
destination="$TARGET_BUILD_DIR/$EXECUTABLE_FOLDER_PATH/slashfs"

cargo build --release --locked -p slashfs-cli --manifest-path "$repo/Cargo.toml"
target_dir="${CARGO_TARGET_DIR:-$repo/target}"
mkdir -p "$(dirname "$destination")"
install -m 755 "$target_dir/release/slashfs" "$destination"

# Sign it as Xcode signs the App, so the signature on the bundle covers it.
if [ "${CODE_SIGNING_ALLOWED:-YES}" = "YES" ]; then
  codesign --force --options runtime --sign "${EXPANDED_CODE_SIGN_IDENTITY:--}" "$destination"
fi
