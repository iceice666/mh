# A stateful stdio peer. jq is already in the CI shell.
set -eu
server=$1
log=$2
echo "$$" >> "$log.pid"
[ "$PWD" = / ] && [ -z "${HOME+x}" ] && [ -n "$PATH" ] || exit 1
request() {
    IFS= read -r line
    id=$(printf '%s\n' "$line" | jq -er --arg method "$1" 'select(.jsonrpc=="2.0" and .method==$method) | .id')
}
result() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
request initialize
printf '%s\n' "$line" | jq -e '.params.protocolVersion=="2025-06-18" and .params.clientInfo.name=="mh" and .params.capabilities=={}' >/dev/null
result '{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}'
IFS= read -r line
printf '%s\n' "$line" | jq -e '.method=="notifications/initialized" and (has("id")|not)' >/dev/null
request tools/list
result '{"tools":[{"name":"first","inputSchema":{"type":"object"}}],"nextCursor":"opaque +/="}'
request tools/list
printf '%s\n' "$line" | jq -e '.params.cursor=="opaque +/="' >/dev/null
case "$server" in
    broken) result '{"tools":[],"nextCursor":"opaque +/="}'; exit 1;;
    stall) exec sleep 60;;
esac
result '{"tools":[{"name":"echo","description":"test","inputSchema":{"type":"object","properties":{"action":{"type":"string"}}},"annotations":{"readOnlyHint":true}}]}'
while request tools/call; do
    echo call >> "$log"
    action=$(printf '%s\n' "$line" | jq -er 'select(.params.name=="echo") | .params.arguments.action')
    case "$action" in
        hang) IFS= read -r cancel
            printf '%s\n' "$cancel" | jq -e --argjson id "$id" '.method=="notifications/cancelled" and .params.requestId==$id and (has("id")|not)' > "$log.cancel"
            trap '' TERM
            exec sleep 60;;
        crash) exit 42;;
        malformed) echo 'not JSON';;
        large) printf '%1100000d' 0;;
        wrong) id=0; result '{"content":[]}';;
        fail) result '{"content":[{"type":"text","text":"bad"}],"isError":true}';;
        error) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"invalid"}}\n' "$id";;
        ok) echo '{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"hello"}}'
            echo '{"jsonrpc":"2.0","id":"server","method":"ping"}'
            IFS= read -r pong
            printf '%s\n' "$pong" | jq -e '.id=="server" and .result=={}' >/dev/null
            result "{\"content\":[{\"type\":\"text\",\"text\":\"$server\"}],\"structuredContent\":{\"ok\":true}}";;
        *) exit 1;;
    esac
done
