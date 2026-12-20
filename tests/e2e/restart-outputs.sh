#!/bin/sh
# Monitors across a restart under ri3-session: what wlr-randr (kanshi, wdisplays) changed stays, as under i3 with xrandr,
# and a monitor that was unplugged stays away (the headless backend notes its monitors in RI3_HEADLESS_MONITORS, as
# real hardware keeps them). Found by tests/fuzz/outputs.py.
M=/src/target/debug/ri3-msg
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
SESSION=$(awk '{ print $4 }' "/proc/$PPID/stat")
[ "$(cat "/proc/$SESSION/comm")" = ri3-session ] || SESSION=$(pgrep -o -x ri3-session)
ri3_pid() { pgrep -x ri3 -P "$SESSION"; }
outputs() { $M -t get_outputs | python3 -c "
import json, sys
print(' '.join(f\"{o['name']}:{o['rect']['x']},{o['rect']['y']},{o['rect']['width']}x{o['rect']['height']}\" for o in json.load(sys.stdin) if o['active']))"; }
restart() {
    old=$(ri3_pid)
    $M restart >/dev/null
    for _ in $(seq 100); do
        new=$(ri3_pid)
        [ -n "$new" ] && [ "$new" != "$old" ] && $M -t get_version >/dev/null 2>&1 && break
        sleep 0.1
    done
    check "another ri3 runs" "$([ -n "$new" ] && [ "$new" != "$old" ] && echo yes)" yes
    sleep 0.5
}
headless() { # JSON: the headless backend's test message (ri3_ipc::MessageType::Ri3HeadlessOutputs)
    python3 -c "
import json, os, socket, struct, sys
s = socket.socket(socket.AF_UNIX); s.connect(os.environ['I3SOCK'])
data = sys.argv[1].encode()
s.sendall(b'i3-ipc' + struct.pack('<II', len(data), 0x72690030) + data)
header = s.recv(14); print(json.loads(s.recv(struct.unpack('<I', header[6:10])[0]))['success'])" "$1"
}

foot -T one sh -c 'sleep 100' & sleep 0.6
wlr-randr --output HEADLESS-2 --scale 2 --pos 1280,0
wlr-randr --output HEADLESS-1 --custom-mode 1600x900
sleep 0.3
check "set with wlr-randr" "$(outputs)" "HEADLESS-1:0,0,1600x900 HEADLESS-2:1280,0,512x384"
restart
check "the same after a restart" "$(outputs)" "HEADLESS-1:0,0,1600x900 HEADLESS-2:1280,0,512x384"

wlr-randr --output HEADLESS-2 --off
restart
check "one turned off stays off" "$(outputs)" "HEADLESS-1:0,0,1600x900"

check "a monitor comes" "$(headless '{"plug": "HEADLESS-3", "size": [800, 600]}')" True
check "and goes" "$(headless '{"unplug": "HEADLESS-1"}')" True
restart
check "an unplugged one stays away" "$(outputs)" "HEADLESS-3:0,0,800x600"
check "the window is still there" "$($M -t get_tree | grep -c '"name":"one"')" 1

echo "== $fails failures"
$M exit >/dev/null
