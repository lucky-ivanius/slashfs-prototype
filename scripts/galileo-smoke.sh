#!/usr/bin/env bash
# The Galileo smoke test (ADR-0007, issue #8): a real `slashfs seed` into a named Drive, then
# `slashfs cat` of every file in separate runs, against 0G Galileo through the dev Coordinator. It
# then seeds again, so the Drive's Head moves on by compare-and-swap from the first Commit.
#
# It signs in with your own `slashfs login` session and uses your own Master Key from the
# macOS Keychain, so run `slashfs login` first. The first time, it makes the Drive
# `galileo-smoke` in your account; if this is your first Drive, `slashfs init` prints your
# Recovery Phrase. Each run commits about 2.5 MiB, counted as your uploaded bytes and paid
# with the dev Coordinator's gas. Run it from anywhere:
#
#   scripts/galileo-smoke.sh
#
# SLASHFS_SMOKE_DRIVE names another Drive to use. SLASHFS_COORDINATOR_URL, SLASHFS_CLERK_ISSUER and
# SLASHFS_CLERK_CLIENT_ID override the built-in Galileo Coordinator and Clerk app, as they do for
# `slashfs` itself.

set -euo pipefail

cd "$(dirname "$0")/.."
cargo build --quiet --release --locked -p slashfs-cli
slashfs="$PWD/target/release/slashfs"
name="${SLASHFS_SMOKE_DRIVE:-galileo-smoke}"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Make the Drive unless an earlier run did. `init` prints a Recovery Phrase to stdout, which
# is left on the terminal; only its messages are read here.
if ! "$slashfs" init "$name" 2>"$work/init.log"; then
  if ! grep -q "already have a Drive named" "$work/init.log"; then
    cat "$work/init.log" >&2
    exit 1
  fi
fi

# A tiny file, one that spans several 256 KiB segments and a few Chunks, and a nested one.
drive="$work/drive"
mkdir -p "$drive/nested/dir"
printf 'hello from the slashfs smoke test\n' >"$drive/tiny.txt"
head -c $((10 * 256 * 1024 + 1)) /dev/urandom >"$drive/several-chunks.bin"
head -c 1500 /dev/urandom >"$drive/nested/dir/small.dat"
files=(tiny.txt several-chunks.bin nested/dir/small.dat)

check_every_file() {
  for path in "${files[@]}"; do
    "$slashfs" cat "$name" "$path" >"$work/out"
    if ! cmp -s "$work/out" "$drive/$path"; then
      echo "galileo-smoke: $path read back different bytes from the ones seeded" >&2
      exit 1
    fi
    echo "galileo-smoke: $path reads back byte-identical" >&2
  done
}

# `seed` reads every file back in the same run too, before it moves the Head.
"$slashfs" seed "$name" "$drive"
check_every_file

# A second Commit: one file changes, the others' Chunks are already in the Drive.
printf 'changed by the second seed\n' >"$drive/tiny.txt"
"$slashfs" seed "$name" "$drive"
check_every_file

echo "galileo-smoke: passed" >&2
