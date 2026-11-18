#!/bin/zsh
# Measures how launchd treats LaunchdSpike.app's agent job. Run ./build.sh first.
#
#   ./measure.sh register | unregister | status
#   ./measure.sh icon                  menu bar icon of the running job, through Accessibility
#   ./measure.sh signal <SIG> <age>    wait until the job has run <age> s, send <SIG>, time the restart
#   ./measure.sh quit                  send the Quit Apple Event, check for 30 s that nothing restarts
#   ./measure.sh finder                open the app from Finder, list every copy that runs for 8 s
#
# The app's own log is ~/Library/Logs/slashfs-launchd-spike.log.
set -euo pipefail
cd "${0:A:h}"

label=com.slashfs.spike.launchd
target=gui/$(id -u)/$label
app=${SPIKE_APP:-$HOME/Applications/LaunchdSpike.app}
exe=$app/Contents/MacOS/LaunchdSpike

now() { perl -MTime::HiRes=time -e 'printf "%.3f\n", time' }
job_pid() { launchctl print $target 2>/dev/null | awk '/^\tpid = /{print $3}' }
copies() { pgrep -f "MacOS/LaunchdSpike" | tr '\n' ' ' }
last_exit() { launchctl print $target 2>/dev/null | awk -F' = ' '/last exit code|last terminating signal/{print $2}' }

wait_for_pid() { # <not this pid> <timeout s>; prints the new pid or nothing
	local old=$1 deadline=$(( $(now) + $2 )) pid
	while (( $(now) < deadline )); do
		pid=$(job_pid)
		if [[ -n $pid && $pid != "$old" ]]; then echo $pid; return; fi
		sleep 0.05
	done
}

icon() {
	local pid=${1:-$(job_pid)}
	osascript -e "tell application \"System Events\" to tell (first process whose unix id is $pid) to get {description, position, size} of every menu bar item of menu bar 2"
}

case ${1:-} in
register | unregister | status) $exe --$1 ;;
icon) echo "pid $(job_pid): $(icon)" ;;
signal)
	sig=$2 age=$3
	pid=$(job_pid)
	[[ -n $pid ]] || pid=$(wait_for_pid "" 30)
	[[ -n $pid ]] || { echo "job not running"; exit 1; }
	started=$(ps -o lstart= -p $pid | xargs -I{} date -j -f "%a %b %d %T %Y" "{}" +%s)
	while (( $(now) < started + age )); do sleep 0.1; done
	ran=$(printf %.1f $(( $(now) - started )))
	t0=$(now)
	kill -$sig $pid
	new=$(wait_for_pid $pid 40)
	if [[ -z $new ]]; then
		echo "SIG$sig after ${ran}s: no restart within 40 s (last exit: $(last_exit))"
	else
		printf "SIG%s after %ss: restarted as %s after %.2f s (last exit: %s)\n" \
			$sig $ran $new $(( $(now) - t0 )) "$(last_exit)"
		sleep 2
		echo "  icon: $(icon $new)"
	fi
	;;
quit)
	pid=$(job_pid)
	osascript -e "tell application id \"$label\" to quit"
	t0=$(now)
	while kill -0 $pid 2>/dev/null; do sleep 0.05; done
	printf "quit: pid %s exited after %.2f s (last exit: %s)\n" $pid $(( $(now) - t0 )) "$(last_exit)"
	new=$(wait_for_pid $pid 30)
	echo "  30 s later: job pid ${new:-none}, copies: $(copies)"
	;;
finder)
	echo "before: job pid $(job_pid), copies: $(copies)"
	osascript -e "tell application \"Finder\" to open POSIX file \"$app\""
	t0=$(now)
	typeset -A seen
	while (( $(now) < t0 + 8 )); do
		for p in $(copies); do
			[[ -n ${seen[$p]:-} ]] || { seen[$p]=1; printf "  +%.2fs copy %s appeared\n" $(( $(now) - t0 )) $p; }
		done
		sleep 0.02
	done
	echo "after 8 s: job pid $(job_pid), copies: $(copies)"
	;;
*)
	sed -n '2,10p' $0
	exit 2
	;;
esac
