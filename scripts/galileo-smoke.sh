#!/usr/bin/env bash
# The Galileo smoke test (ADR-0007): a real `proofs seed`, then `proofs cat` of every file in
# separate runs, against 0G Galileo through the dev Relayer.
#
# It signs in with your own `proofs login` session from the macOS Keychain, so run
# `proofs login` first. Each run commits about 2.5 MiB, charged to your quota and paid with
# the dev Relayer's gas. Run it from anywhere:
#
#   scripts/galileo-smoke.sh
#
# PROOFS_RELAYER_URL, PROOFS_CLERK_ISSUER and PROOFS_CLERK_CLIENT_ID override the built-in
# Galileo Relayer and Clerk app, as they do for `proofs` itself.

set -euo pipefail

cd "$(dirname "$0")/.."
cargo build --quiet --release --locked -p proofs-cli
proofs="$PWD/target/release/proofs"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# A tiny file, one that spans several 256 KiB segments and a few Chunks, and a nested one.
drive="$work/drive"
mkdir -p "$drive/nested/dir"
printf 'hello from the proofs smoke test\n' >"$drive/tiny.txt"
head -c $((10 * 256 * 1024 + 1)) /dev/urandom >"$drive/several-chunks.bin"
head -c 1500 /dev/urandom >"$drive/nested/dir/small.dat"
files=(tiny.txt several-chunks.bin nested/dir/small.dat)

# `seed` reads every file back in the same run too. The Head holds the Drive Key, so it
# stays in this variable and is never printed.
head=$("$proofs" seed "$drive")

for path in "${files[@]}"; do
  "$proofs" cat "$head" "$path" >"$work/out"
  if ! cmp -s "$work/out" "$drive/$path"; then
    echo "galileo-smoke: $path read back different bytes from the ones seeded" >&2
    exit 1
  fi
  echo "galileo-smoke: $path reads back byte-identical" >&2
done

echo "galileo-smoke: passed" >&2
