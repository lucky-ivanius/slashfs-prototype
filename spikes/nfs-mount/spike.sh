#!/bin/zsh
# Helper for the issue #1 spike. Usage:
#   spike.sh mount   [mountpoint] [port]   mount the running spike server (pre-spike SPEC §6 options)
#   spike.sh unmount [mountpoint]          unmount it
set -eu
cmd=${1:?mount|unmount}
mnt=${2:-$HOME/Proofs/spike}
port=${3:-11111}
case $cmd in
  mount)
    mkdir -p "$mnt"
    /sbin/mount_nfs -o "vers=3,tcp,port=$port,mountport=$port,locallocks,rwsize=1048576,hard" localhost:/ "$mnt"
    ;;
  unmount)
    /sbin/umount "$mnt"
    ;;
  *)
    echo "unknown command $cmd" >&2
    exit 2
    ;;
esac
