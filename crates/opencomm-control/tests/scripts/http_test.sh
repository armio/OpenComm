#!/bin/bash
# Raw JSON-RPC and the security checks with curl. usage: http_test.sh BINARY PORT, with OPENCOMM_HOME set
set -euo pipefail
export NO_PROXY=127.0.0.1,localhost
U=http://127.0.0.1:$2/mcp
T=$("$1" mcp token)
BODY=$(mktemp "$OPENCOMM_HOME/body.XXXXXX")
trap 'rm -f "$BODY"' EXIT
FAILED=0
H=(-H "Content-Type: application/json" -H "Accept: application/json, text/event-stream")
A=(-H "Authorization: Bearer $T")
INIT='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"curl","version":"1"}}}'

check() { # name, expected code, text in the body, curl arguments
    local code
    code=$(curl -s -o "$BODY" -w '%{http_code}' "${@:4}" || true)
    if [ "$code" = "$2" ] && { [ -z "$3" ] || grep -qF -- "$3" "$BODY"; }; then echo "pass  $1 -> $code"
    else echo "FAIL  $1 -> $code, expected $2 with '$3': $(head -c 300 "$BODY")"; FAILED=1; fi
}
call() { echo "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"$1\",\"arguments\":$2$3}}"; }
META=',"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"curl","version":"1"},"io.modelcontextprotocol/clientCapabilities":{}}'

check "initialize 2025-11-25" 200 '"protocolVersion":"2025-11-25"' "${H[@]}" "${A[@]}" -d "$INIT" "$U"
check "get_status without a session" 200 '"isError":false' "${H[@]}" "${A[@]}" -H "MCP-Protocol-Version: 2025-11-25" -d "$(call get_status '{}' '')" "$U"
check "a refused patch names the key" 200 'vad.sensitivity' "${H[@]}" "${A[@]}" -H "MCP-Protocol-Version: 2025-11-25" -d "$(call update_config '{"patch":{"vad":{"sensitivity":300}}}' '')" "$U"
check "2026-07-28 without initialize" 200 'next_since_id' "${H[@]}" "${A[@]}" -H "MCP-Protocol-Version: 2026-07-28" -H "Mcp-Method: tools/call" -H "Mcp-Name: get_transcript" -d "$(call get_transcript '{"limit":1}' "$META")" "$U"
check "no token" 401 'token' "${H[@]}" -d "$INIT" "$U"
check "wrong token" 401 'token' "${H[@]}" -H "Authorization: Bearer nope" -d "$INIT" "$U"
check "foreign Host (DNS rebinding)" 403 '' "${H[@]}" "${A[@]}" -H "Host: evil.example:$2" -d "$INIT" "$U"
check "foreign Origin" 403 '' "${H[@]}" "${A[@]}" -H "Origin: http://evil.example" -d "$INIT" "$U"
check "localhost Origin" 403 '' "${H[@]}" "${A[@]}" -H "Origin: http://localhost:3000" -d "$INIT" "$U"
check "Host localhost" 200 'opencomm' "${H[@]}" "${A[@]}" -d "$INIT" "http://localhost:$2/mcp"
check "GET" 405 '' "${A[@]}" -H "Accept: text/event-stream" "$U"
check "another path" 404 '' "${A[@]}" "http://127.0.0.1:$2/"
check "2 MB body" 413 '' "${H[@]}" "${A[@]}" --data-binary @<(head -c 2000000 /dev/zero | tr '\0' 'a') "$U"
[ $FAILED = 0 ] && echo "http_test: ALL PASSED"
exit $FAILED
