#!/bin/zsh
# Runs a command against the mount with a reply delay in force, and samples every 250 ms
# whether macOS flags the mount as not responding (nfsstat -m) and whether new windows appear.
#
# Usage: probe.sh '<control file contents>' <command...>
#   probe.sh 'lookup 12000' stat ~/Proofs/spike/missing
#   probe.sh 'writerate 8388608' dd if=/dev/zero of=~/Proofs/spike/w.bin bs=1m count=64
set -u
control=${1?control line, may be empty}
shift
mnt=$HOME/Proofs/spike
here=${0:A:h}
now() { perl -MTime::HiRes=time -e 'printf "%.3f", time'; }
win_ids() { "$here/target/windows" | awk -F'\t' '{print $4 "\t" $1 "\t" $3}' | sort; }

echo "===== probe [$control] $* =====" >> /tmp/nfs-spike.log
win_ids > /tmp/probe-windows-before
print -r -- "$control" > /tmp/nfs-spike-delay
t0=$(now)
perl -e 'alarm 300; exec @ARGV' "$@" > /tmp/probe-cmd.out 2>&1 &
pid=$!
flagged="" cleared="" windows=""
while kill -0 $pid 2>/dev/null; do
  t=$(printf "%.1f" $(( $(now) - t0 )))
  st=$(perl -e 'alarm 2; exec @ARGV' nfsstat -m 2>/dev/null | grep -A20 "$mnt" | grep -m1 "Status flags" | sed 's/.*Status flags: //')
  if [[ $st != "0x0" && -n $st && -z $flagged ]]; then flagged="${t}s ($st)"; fi
  if [[ $st == "0x0" && -n $flagged && -z $cleared ]]; then cleared="${t}s"; fi
  for w in ${(f)"$(win_ids | comm -13 /tmp/probe-windows-before -)"}; do
    id=${w%%$'\t'*}
    [[ -z $id || $windows == *"id=$id "* ]] && continue
    windows+="${t}s id=$id ${${w#*$'\t'}//$'\t'/ }; "
  done
  sleep 0.25
done
wait $pid
rc=$?
t1=$(now)
: > /tmp/nfs-spike-delay
printf "[%s] %s\n  exit=%s elapsed=%.2fs\n" "$control" "$*" $rc $(( t1 - t0 ))
echo "  not responding: ${flagged:-never}${cleared:+, cleared at $cleared}"
echo "  new windows:    ${windows:-none}"
sed 's/^/  | /' /tmp/probe-cmd.out | tail -3
