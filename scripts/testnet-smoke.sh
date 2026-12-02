#!/usr/bin/env bash
# Seeds a Drive on testnet through the dev Coordinator, mounts it, compares the mount with the
# seeded folder and unmounts, then changes a file and does it all again. Run `slashfs login`
# first, then `scripts/testnet-smoke.sh` from anywhere, on macOS. Each run commits about 2.5 MiB.
# SLASHFS_SMOKE_DRIVE names the Drive, `testnet-smoke` by default; it is made if missing

set -euo pipefail

cd "$(dirname "$0")/.."
cargo build --quiet --release --locked -p slashfs-cli
slashfs="$PWD/target/release/slashfs"
export SLASHFS_NETWORK=testnet
name="${SLASHFS_SMOKE_DRIVE:-testnet-smoke}"
# The Drive's Slug, made from its name as slashfs makes it
slug=$(printf '%s' "$name" | LC_ALL=C tr '[:upper:]' '[:lower:]' |
  LC_ALL=C sed -E 's/[^a-z0-9]+/-/g; s/^-//; s/-$//')
if [ -z "$slug" ]; then
  echo "testnet-smoke: the Drive name $name has no Slug; give it Latin letters or digits" >&2
  exit 1
fi

work=$(mktemp -d)
# The mountpoint's parent is kept apart from $work, so cleaning up never deletes through a mount
mount_parent=$(cd "$(mktemp -d)" && pwd -P)
mnt="$mount_parent/mnt"
mount_pid=

cleanup() {
  if [ -n "$mount_pid" ]; then
    "$slashfs" unmount --force "$mnt" >/dev/null 2>&1 || true
    wait "$mount_pid" 2>/dev/null || true
  fi
  # rmdir, not rm -rf: a Drive still mounted there is left alone
  rmdir "$mnt" "$mount_parent" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

if ! "$slashfs" drives get "$slug" >/dev/null 2>&1; then
  echo "testnet-smoke: making Drive $name" >&2
  "$slashfs" drives create "$name"
fi

drive="$work/drive"
mkdir -p "$drive/nested/dir"
printf 'hello from the slashfs smoke test\n' >"$drive/tiny.txt"
head -c $((10 * 256 * 1024 + 1)) /dev/urandom >"$drive/several-chunks.bin"
head -c 1500 /dev/urandom >"$drive/nested/dir/small.dat"

# Mounts the Drive, waits until it shows the seeded files, compares it with $drive, unmounts
mount_and_compare() {
  "$slashfs" mount "$slug" "$mnt" 2>"$work/mount.log" &
  mount_pid=$!
  local waited=0
  until [ -f "$mnt/tiny.txt" ]; do
    if ! kill -0 "$mount_pid" 2>/dev/null; then
      echo "testnet-smoke: the mount stopped before showing the Drive's files:" >&2
      cat "$work/mount.log" >&2
      mount_pid=
      exit 1
    fi
    if [ "$waited" -ge 120 ]; then
      echo "testnet-smoke: the mount showed no files within 60 s" >&2
      cat "$work/mount.log" >&2
      exit 1
    fi
    sleep 0.5
    waited=$((waited + 1))
  done

  if ! diff -r "$drive" "$mnt" >&2; then
    echo "testnet-smoke: the mounted Drive differs from the folder seeded into it" >&2
    exit 1
  fi
  echo "testnet-smoke: the mounted Drive matches the seeded folder" >&2

  "$slashfs" unmount "$mnt"
  local pid=$mount_pid
  mount_pid=
  if ! wait "$pid"; then
    echo "testnet-smoke: the mount quit with an error:" >&2
    cat "$work/mount.log" >&2
    exit 1
  fi
}

"$slashfs" -y drives seed "$slug" "$drive"
mount_and_compare

printf 'changed by the second seed\n' >"$drive/tiny.txt"
"$slashfs" -y drives seed "$slug" "$drive"
mount_and_compare

echo "testnet-smoke: passed" >&2
