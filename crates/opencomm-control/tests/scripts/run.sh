#!/bin/bash
# All protocol tests against examples/fake_app.rs. usage: run.sh PYTHON, a Python with the package mcp 2.4
set -euo pipefail
PY=$1 D=$(cd "$(dirname "$0")" && pwd)
cargo build -q -p opencomm-control --example fake_app
B=${CARGO_TARGET_DIR:-$(cargo metadata --format-version 1 --no-deps | "$PY" -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')}/debug/examples/fake_app
# A short path: the path of a Unix socket has at most 103 bytes.
export OPENCOMM_HOME; OPENCOMM_HOME=$(mktemp -d "${TMPDIR:-/tmp}/oc.XXXXXX")
stop() {
    # Only the process that these scripts started.
    [ -f "$OPENCOMM_HOME/run/fake_app.pid" ] && kill "$(cat "$OPENCOMM_HOME/run/fake_app.pid")" 2> /dev/null || true
    rm -rf "$OPENCOMM_HOME"
}
trap stop EXIT
"$D/ops_test.sh" "$B" "$PY"
PORT=$("$B" config get mcp.port)
"$D/http_test.sh" "$B" "$PORT"
"$PY" "$D/client_test.py" "$B" "$PORT"
