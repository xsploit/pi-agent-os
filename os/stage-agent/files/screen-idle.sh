#!/bin/bash
# Dims the built-in panel after 2 minutes without touch and blacks it out after 5. Only the
# backlight changes: switching the output off could also power down the touch controller.
# Change the times in /etc/piagent/screen.conf (DIM_S=, OFF_S=).
DIM_S=120 OFF_S=300
[ ! -f /etc/piagent/screen.conf ] || . /etc/piagent/screen.conf
B="$(ls -d /sys/class/backlight/* 2>/dev/null | head -1)"; [ -n "$B" ] && [ -w "$B/brightness" ] || exit 0
S="${XDG_STATE_HOME:-$HOME/.local/state}/piagent-screen"; mkdir -p "$(dirname "$S")"
max="$(cat "$B/max_brightness")"; low=$(( max / 10 )); [ "$low" -gt 0 ] || low=1
get() { cat "$B/brightness"; }
put() { echo "$1" > "$B/brightness"; }
case "${1:-}" in
	dim) v="$(get)"; [ "$v" -le "$low" ] || { echo "$v" > "$S"; put "$low"; };;
	off) v="$(get)"; [ "$v" -le "$low" ] || echo "$v" > "$S"; put 0;;
	on) v="$(cat "$S" 2>/dev/null)"; [ "$(get)" -gt "$low" ] || put "${v:-$(( max / 2 ))}";;
	*)	"$0" on # a restart while black must not leave the screen dark
		exec swayidle -w timeout "$DIM_S" "$0 dim" resume "$0 on" timeout "$OFF_S" "$0 off" resume "$0 on";;
esac
