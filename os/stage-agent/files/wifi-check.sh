#!/bin/bash
# The Pi's Wi-Fi can look connected while nothing gets through. If the router stops answering,
# reconnect; if that does not help, reload the Wi-Fi driver. Run every minute by a timer.
S=/run/piagent-wifi-fails
dev="$(nmcli -t -f DEVICE,TYPE,STATE dev 2>/dev/null | awk -F: '$2=="wifi" && $3=="connected" {print $1; exit}')"
gw="$(ip -4 route show default ${dev:+dev "$dev"} | awk '{print $3; exit}')"
if [ -n "$dev" ] && [ -n "$gw" ]; then
	ping -q -c 3 -W 2 -I "$dev" "$gw" >/dev/null 2>&1 && { rm -f $S; exit 0; }
	# some routers ignore ping: an answer to ARP also counts, but only with a fresh entry
	ip neigh flush to "$gw" dev "$dev"; ping -q -c 1 -W 2 -I "$dev" "$gw" >/dev/null 2>&1
	timeout 4 bash -c "</dev/tcp/$gw/53" 2>/dev/null || timeout 4 bash -c "</dev/tcp/$gw/80" 2>/dev/null && { rm -f $S; exit 0; }
elif [ -z "$(nmcli -t -f TYPE,AUTOCONNECT con show 2>/dev/null | grep -x '802-11-wireless:yes')" ] || [ "$(nmcli radio wifi)" != enabled ]; then exit 0; fi
n=$(( $(cat $S 2>/dev/null || echo 0) + 1 )); echo "$n" > $S
echo "Wi-Fi check failed $n time(s) in a row"
case "$n" in
	3|8) dev="${dev:-wlan0}"; echo "reconnecting $dev"; nmcli dev disconnect "$dev"; sleep 2; nmcli dev connect "$dev";;
	5|12|30|60) echo "reloading the Wi-Fi driver"; modprobe -r brcmfmac_wcc brcmfmac 2>/dev/null; sleep 2; modprobe brcmfmac; sleep 8; nmcli dev connect wlan0;;
esac
