#!/usr/bin/env bash
set -euo pipefail
export PIAGENT_ETC=/etc/piagent PIAGENT_BROWSER_HEADLESS=1
export TOKIO_WORKER_THREADS=2
state=/run/e2e
install -d -m700 "$state"
install -d "$PIAGENT_ETC" /run/dbus
install -d -m1777 /tmp/.X11-unix
cat > "$PIAGENT_ETC/agent.toml" <<'TOML'
[providers.vercel]
base_url = "http://127.0.0.1:47801/v1"
[roles.watcher]
provider = "vercel"
[team]
computer_use = true
[general]
approval_timeout_s = 30
local_hosts = ["127.0.0.1:47801"]
TOML
(umask 077
 echo 'AI_GATEWAY_API_KEY=dummy-e2e-gateway' > "$PIAGENT_ETC/keys.env"
 cat > "$PIAGENT_ETC/secrets.toml" <<'TOML'
[TEST]
value = "dummy-e2e-sentinel"
tools = ["http_request"]
hosts = ["127.0.0.1"]
[WEB]
value = "dummy-web-secret"
tools = ["browser_type"]
hosts = ["127.0.0.1"]
TOML
)
dbus-daemon --system --fork
as_user() {
    local user=$1
    shift
    setpriv --reuid="$user" --regid="$user" --init-groups -- env HOME="/home/$user" USER="$user" \
        XDG_RUNTIME_DIR="/run/user/$(id -u "$user")" "$@"
}
pi() { as_user pi agent "$@"; }
wait_for() {
    local end=$((SECONDS + 25))
    until "$@"; do
        if (( SECONDS >= end )); then echo "Timed out waiting for $*" >&2; return 1; fi
        sleep 0.15
    done
}
has_display() {
    local sock
    for sock in "$1"/wayland-*; do [[ -S "$sock" ]] && return 0; done
    return 1
}
for user in pi agent; do
    rt="/run/user/$(id -u "$user")"
    install -d -m700 -o "$user" -g "$user" "$rt"
    as_user "$user" dbus-daemon --session --address="unix:path=$rt/bus" --fork
    as_user "$user" env WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
        WLR_HEADLESS_OUTPUTS=1 DBUS_SESSION_BUS_ADDRESS="unix:path=$rt/bus" labwc > "$state/labwc-$user.log" 2>&1 &
    wait_for has_display "$rt" || { cat "$state/labwc-$user.log"; exit 1; }
done
python3 fake_model.py > "$state/http.log" 2>&1 &
wait_for curl -fs -o /dev/null http://127.0.0.1:47801/ready
broker_ready() { pi status >/dev/null 2>&1; }
start_broker() {
    agentd broker >> "$state/broker.log" 2>&1 &
    broker=$!
    wait_for broker_ready || { tail "$state/broker.log" >&2; return 1; }
}
start_broker
as_user agent agentd brain > "$state/brain.log" 2>&1 &
# shellcheck source-path=SCRIPTDIR
source ./scenarios.sh
run_scenarios
