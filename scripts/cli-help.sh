#!/usr/bin/env bash
# Runs `--help` for every command of a slashfs binary, failing on any error or empty output: scripts/cli-help.sh <path/to/slashfs>

set -euo pipefail

bin="${1:?usage: $0 <path/to/slashfs>}"
queue=("")
i=0
while [ "$i" -lt "${#queue[@]}" ]; do
  path="${queue[$i]}"
  i=$((i + 1))
  echo "slashfs${path} --help"
  # shellcheck disable=SC2086 # $path is a list of command words
  if ! out=$("$bin" $path --help); then
    echo "failed: slashfs${path} --help" >&2
    exit 1
  fi
  if [ -z "$out" ]; then
    echo "no output: slashfs${path} --help" >&2
    exit 1
  fi
  subs=$(printf '%s\n' "$out" | awk '/^Commands:$/ { on = 1; next } on && /^$/ { on = 0 } on && /^  [^ ]/ { print $1 }')
  for sub in $subs; do
    [ "$sub" = help ] || queue+=("$path $sub")
  done
done
echo "checked ${#queue[@]} commands"
