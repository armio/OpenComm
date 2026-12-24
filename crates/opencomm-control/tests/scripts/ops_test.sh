#!/bin/bash
# Life of the server: closed app, port change, busy port, read_only, disabled, crash.
# usage: ops_test.sh BINARY PYTHON, with OPENCOMM_HOME set to an empty folder. Leaves the app running.
set -euo pipefail
export NO_PROXY=127.0.0.1,localhost
B=$1 PY=$2 D=$(cd "$(dirname "$0")" && pwd)
port() { "$PY" -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'; }
http() { "$B" status --json | "$PY" -c 'import json, sys; m = json.load(sys.stdin)["mcp_http"]; print(m["state"], m["url"])'; }
expect() { # what, expected text, seconds to wait
    local got="" end=$((SECONDS + $3))
    while :; do
        got=$(http)
        [ "$got" = "$2" ] && { echo "pass  $1: $got"; return; }
        [ $SECONDS -ge $end ] && { echo "FAIL  $1: $got, expected $2"; exit 1; }
        sleep 0.1
    done
}
on() { echo "listening http://127.0.0.1:$1/mcp"; }
tool() { # port, tool, arguments
    curl -s "${@:4}" -H "Authorization: Bearer $("$B" mcp token)" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" \
        -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$2\",\"arguments\":$3}}" "http://127.0.0.1:$1/mcp"
}
P1=$(port) P2=$(port) P3=$(port) P4=$(port)

echo "# the bridge with a closed app"
"$PY" "$D/offline_test.py" "$B" "$P1"
expect "the app started by launch_app" "$(on "$P1")" 5

echo "# a port change over HTTP: the answer arrives, then the server moves"
tool "$P1" update_config "{\"patch\":{\"mcp\":{\"port\":$P2}}}" | grep -q mcp_restart
expect "new port" "$(on "$P2")" 3

echo "# a port change while a long poll is pending"
tool "$P2" wait_for_messages '{"timeout_s":30}' -w '\n%{http_code} after %{time_total} s\n' > "$OPENCOMM_HOME/poll" & POLL=$!
sleep 0.5
"$B" config set mcp.port "$P3" > /dev/null
wait $POLL
grep -q '"timed_out":true' "$OPENCOMM_HOME/poll"
echo "pass  the poll ended with $(tail -1 "$OPENCOMM_HOME/poll")"
expect "new port" "$(on "$P3")" 3

echo "# a busy port"
"$PY" -c "import socket, time; s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(('127.0.0.1', $P4)); s.listen(); time.sleep(3)" &
sleep 0.5
"$B" config set mcp.port "$P4" > /dev/null
expect "reported" "port_busy None" 2
expect "taken as soon as it is free" "$(on "$P4")" 10

echo "# read_only"
"$B" config set mcp.access read_only > /dev/null
tool "$P4" stop_capture '{}' | grep -q '"text":"read_only' && echo "pass  an agent cannot change anything"
"$B" config set mcp.access full > /dev/null && echo "pass  the command line can"

echo "# transcript --follow --json"
"$B" transcript --follow --json -n 0 > "$OPENCOMM_HOME/follow" & FOLLOW=$!
sleep 0.7
"$B" inject 1 "Me copias, FOH?"
"$B" inject 2 "Go cue 42"
sleep 0.7
kill $FOLLOW
"$PY" -c 'import json, sys; m = [json.loads(l) for l in open(sys.argv[1])]; assert [x["text"] for x in m] == ["Me copias, FOH?", "Go cue 42"], m; print("pass ", len(m), "messages")' "$OPENCOMM_HOME/follow"

echo "# HTTP off"
"$B" config set mcp.enabled false > /dev/null
expect "disabled" "disabled None" 3
curl -s -o /dev/null "http://127.0.0.1:$P4/mcp" && { echo "FAIL  still listening"; exit 1; }
"$B" config set mcp.enabled true > /dev/null
expect "on again" "$(on "$P4")" 3

echo "# kill -9 leaves a stale socket"
kill -9 "$(cat "$OPENCOMM_HOME/run/fake_app.pid")"
sleep 0.3
CODE=0; "$B" status 2> /dev/null || CODE=$?
[ $CODE = 3 ] && echo "pass  status exits with 3" || { echo "FAIL  status exits with $CODE"; exit 1; }
"$B" launch
expect "after the restart" "$(on "$P4")" 5
echo "ops_test: ALL PASSED"
