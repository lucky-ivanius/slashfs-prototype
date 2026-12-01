#!/usr/bin/env bash
# Seeds a Drive on 0G Galileo through the dev Coordinator, reads every file back, then seeds again.
# Run `slashfs login` first, then `scripts/galileo-smoke.sh` from anywhere. Each run commits about
# 2.5 MiB. SLASHFS_SMOKE_DRIVE picks the Drive, `galileo-smoke` by default

set -euo pipefail

cd "$(dirname "$0")/.."
cargo build --quiet --release --locked -p slashfs-cli
slashfs="$PWD/target/release/slashfs"
name="${SLASHFS_SMOKE_DRIVE:-galileo-smoke}"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if ! "$slashfs" init "$name" 2>"$work/init.log"; then
  if ! grep -q "already have a Drive named" "$work/init.log"; then
    cat "$work/init.log" >&2
    exit 1
  fi
fi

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

"$slashfs" seed "$name" "$drive"
check_every_file

printf 'changed by the second seed\n' >"$drive/tiny.txt"
"$slashfs" seed "$name" "$drive"
check_every_file

echo "galileo-smoke: passed" >&2
