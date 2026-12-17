#!/bin/sh
M=/src/target/debug/ri3-msg
A=/src/target/debug/ri3-agent
foot -T user-terminal sh -c 'echo user here; sleep 120' & sleep 1
$A session start demo
$A --session demo launch "foot -T agent-terminal sh -c 'cat'"
sleep 2
$A --session demo type 'Zażółć gęślą jaźń: ok!'
$A --session demo key Return
sleep 1
$A --session demo windows
$A --session demo screenshot -o /src/target/e2e/agent-session.png
echo "user focus: $($M -t get_tree | python3 -c "
import json,sys
def f(n):
    if n['focused']: return n['name']
    for c in n['nodes']+n['floating_nodes']:
        r=f(c)
        if r: return r
print(f(json.load(sys.stdin)))")"
echo "the user's window list:"; /src/target/debug/examples/foreign_toplevels list
$M -t get_workspaces | python3 -c "import json,sys; print([(w['name'], w['focused']) for w in json.load(sys.stdin)])"
/src/target/debug/ri3-agent user-screenshot -o /src/target/e2e/agent-user-view.png >/dev/null
$M 'workspace "11: demo"' >/dev/null; sleep 1
echo "while user is in the session:"; $A --session demo key Return
$M 'workspace 1' >/dev/null; sleep 1
echo "after user left:"; $A --session demo key Return
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"screenshot","arguments":{"session":"demo"}}}' \
  | $A mcp | python3 -c "
import json,sys
for line in sys.stdin:
    r=json.loads(line)
    res=r.get('result',{})
    if 'tools' in res: print('tools:', len(res['tools']), [t['name'] for t in res['tools']][:6], '...')
    elif 'content' in res: print('call:', [(c['type'], len(c.get('data','')) or c.get('text')) for c in res['content']])
    else: print('init:', res.get('serverInfo'))"
$A session list
$A session stop demo
$M exit >/dev/null
