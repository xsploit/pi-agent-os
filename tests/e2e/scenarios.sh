# Sourced by entrypoint.sh in a fresh, network-isolated container.
submit() {
    id=$(pi ask -b "$1")
    test -n "$id"
}
is_done() { pi task "$id" | jq -e --arg answer "$1 complete" '.task.status == "done" and .task.result == $answer' >/dev/null; }
finish() { wait_for is_done "$1"; }
approval_id() {
    pi approvals | jq -er --arg task "$id" '.[] | select(.task_id == $task and (.review | startswith("LOOKS-RIGHT"))) | .id'
}
pending() { approval=$(approval_id); }
# Assert against the tool response in a subsequent model request, scoped to its call ID.
tool_text() {
    jq -ser --arg call "$1" '[.[].messages[] | select(.role == "tool" and .tool_call_id == $call)][-1].content // empty' "$state/requests.jsonl"
}
audit() {
    pi audit 100 | awk -v tool="$1" -v decision="$2" '$3 == tool && $4 == decision {found=1} END {exit !found}'
    # CLI rows omit task IDs. Check that the matching record belongs to this task.
    test "$(sqlite3 /var/lib/piagent/state.db "SELECT count(*) FROM audit WHERE task_id='$id' AND tool='$1' AND decision='$2'")" = 1
}
happy() {
    pi happy | grep -Fx 'happy complete'
    id=$(pi tasks | awk '$NF == "happy" {print $1}')
    is_done happy
    test "$(stat -c %U /home/agent/e2e.txt)" = agent
    test "$(cat /home/agent/e2e.txt)" = ok
    audit system_info allow
    audit shell allow
}
block() {
    submit block
    finish block
    [[ $(tool_text block-0) == BLOCKED* ]]
    test -s /etc/debian_version
    test -x /usr/bin/agentd
    audit shell block
}
approvals() {
    submit allow
    wait_for pending
    test ! -e /home/agent/allow
    pi approve "$approval" once | jq -e '.status == "approved"'
    finish allow
    test "$(cat /home/agent/allow)" = ran
    audit shell ask:approved

    submit deny
    wait_for pending
    pi deny "$approval" 'keep it running' | jq -e '.status == "denied"'
    finish deny
    [[ $(tool_text deny-0) == 'DENIED by the human'*'keep it running'* ]]
    test ! -e /home/agent/deny
    audit shell ask:denied
}
identity() {
    submit identity
    wait_for pending
    if as_user agent agent approve "$approval" >"$state/forbidden" 2>&1; then return 1; fi
    grep -F 'not allowed' "$state/forbidden"
    if as_user agent cat /var/lib/piagent/web.token > /dev/null 2>"$state/forbidden"; then return 1; fi
    grep -Fi 'permission denied' "$state/forbidden"
    test "$(approval_id)" = "$approval"
    pi deny "$approval" cleanup >/dev/null
    finish identity
    test ! -e /home/agent/identity
}
sentinel() {
    submit sentinel
    finish sentinel
    test "$(cat "$state/received-header")" = 'Bearer dummy-e2e-sentinel'
    [[ $(tool_text sentinel-0) == '[BEGIN EXTERNAL CONTENT'*'Received Bearer {{secret:TEST}}'*'[END EXTERNAL CONTENT]'* ]]
    [[ $(tool_text sentinel-1) == 'BLOCKED by Sentinel'* ]]
    audit http_request allow
    audit shell secret-denied
}
browser() {
    submit browser
    finish browser
    test "$(cat "$state/form-receipt")" = 'value=chromium+proof'
    for tool in browser_open browser_type browser_click; do audit "$tool" allow; done
    [[ $(tool_text browser-0) == '[browser agent report]'*'form complete'* ]]
}
desktop() {
    submit desktop
    finish desktop
    tool_text desktop-0 | sed '1d;$d' | jq -e '(.toplevels | type) == "array"'
    jq -ser '[.[] | select(.messages[1].content == "desktop") | .messages[] |
        select(.role == "user" and (.content|type) == "array") | .content[] |
        select(.type == "image_url") | .image_url.url][-1]' "$state/requests.jsonl" > "$state/image.url"
    cut -d, -f2 "$state/image.url" | base64 -d > "$state/screenshot"
    case "$(cut -d, -f1 "$state/image.url")" in
        data:image/png\;base64) test "$(od -An -tx1 -N8 "$state/screenshot" | xargs)" = '89 50 4e 47 0d 0a 1a 0a';;
        data:image/jpeg\;base64) test "$(od -An -tx1 -N3 "$state/screenshot" | xargs)" = 'ff d8 ff';;
        *) return 1;;
    esac
    audit list_windows allow
    audit screenshot allow
}
mcp_call() {
    curl -fsS --json "$(jq -nc --arg method "$1" --argjson params "$2" '{jsonrpc:"2.0",id:1,$method,$params}')" \
        -H "Authorization: Bearer $token" http://127.0.0.1:47800/mcp
}
mcp() {
    local token
    token=$(as_user agent cat /var/lib/piagent/mcp.token)
    mcp_call initialize '{}' | jq -e '.result.serverInfo.name == "piagent"'
    mcp_call tools/list '{}' | jq -e 'any(.result.tools[]; .name == "shell")'
    mcp_call tools/call '{"name":"system_info","arguments":{}}' | jq -e '.result.content[0].text | fromjson | .os | contains("trixie")'
    test "$(curl -sS -o /dev/null -w '%{http_code}' --json '{"id":1,"method":"initialize"}' \
        -H 'Authorization: Bearer wrong' http://127.0.0.1:47800/mcp)" = 401
}
dbus_rpc() {
    as_user pi busctl --json=short call org.piagent.Agent1 /org/piagent/Agent1 org.piagent.Agent1 "$@" | jq -er '.data[0] | fromjson'
}
dbus() {
    dbus_rpc Status | jq -e '.autonomy == "full"'
    id=$(dbus_rpc Submit s dbus | jq -er 'select(.source == "dbus") | .id')
    finish dbus
}
restart() {
    submit restart
    wait_for test -e "$state/interrupted"
    pi task "$id" | jq -e '.task.status == "running"'
    kill -KILL "$broker"
    wait_for test ! -e "/proc/$broker"
    start_broker
    finish restart
    grep -F 're-queued 1 interrupted task' "$state/broker.log"
    jq -se '[.[] | select(.messages[1].content == "restart")] | length == 2' "$state/requests.jsonl"
}
model_privacy() {
    test -s "$state/requests.jsonl"
    if grep -Eq 'dummy-e2e-(sentinel|gateway)' "$state/requests.jsonl"; then
        echo "Unexpected fixture credential in model body"; return 1
    fi
    jq -se 'any(.[]; .messages[0].content | contains("strict reviewer"))' "$state/requests.jsonl"
}
run_scenarios() {
    local result failed=0 scenario
    local -a table=()
    for scenario in happy block approvals identity sentinel browser desktop mcp dbus restart model_privacy; do
        set +e
        (set -Eeuo pipefail; trap 'echo "Failure at line $LINENO: $BASH_COMMAND" >&2' ERR; "$scenario") > "$state/$scenario.log" 2>&1
        result=$?
        set -e
        if (( result )); then
            table+=("FAIL  $scenario"); failed=1
            cat "$state/$scenario.log" >&2
        else
            table+=("PASS  $scenario")
        fi
    done
    printf '%s\n' "${table[@]}"
    return "$failed"
}
