#!/bin/sh
# Monitor setup: `output` lines with a fractional scale and a rotation (outputs.config), then changes through
# wlr-output-management if wlr-randr is installed, undone by a reload.
M=/src/target/debug/ri3-msg
outputs() { $M -t get_outputs | python3 -c "import json,sys; [print(' ', o['name'], o['rect']) for o in json.load(sys.stdin)]"; }
foot -T one sh -c 'echo drawn at scale 1.5; sleep 60' & sleep 1
echo "from the config:"; outputs
/src/target/debug/ri3-agent user-screenshot -o /src/target/e2e/outputs.png >/dev/null
# Layer surfaces at the edge of a scaled output: their position has to be scaled too.
E=/src/target/e2e
P="python3 /src/tests/e2e/png.py"
/src/target/debug/ri3-nagbar -e bottom -m hello & NAGBAR=$!
sleep 0.7
grim -o HEADLESS-1 $E/outputs-nagbar.png
[ "$($P $E/outputs-nagbar.png 4 1074)" = 900000 ] && echo "ok: a bar at the bottom at scale 1.5" || echo "FAIL: no bar at the bottom"
kill $NAGBAR
if command -v wlr-randr >/dev/null; then
    wlr-randr --output HEADLESS-2 --scale 2 --transform normal --pos 0,720; echo "wlr-randr exit $?"
    echo "after wlr-randr:"; outputs
    $M reload >/dev/null; sleep 0.5
    echo "after reload:"; outputs
else
    echo "wlr-randr is not installed, skipping wlr-output-management"
fi

# A scale whose logical size is not a whole number: the tiles reach the edge of the output, as do layer surfaces.
# Found by tests/fuzz/outputs.py.
wlr-randr --output HEADLESS-2 --custom-mode 1024x768 --scale 1.25 --transform normal
sleep 0.3
ws_rect=$($M -t get_workspaces | python3 -c "
import json, sys
print(*[f\"{w['rect']['width']}x{w['rect']['height']}\" for w in json.load(sys.stdin) if w['visible'] and w['output'] == 'HEADLESS-2'])")
out_rect=$($M -t get_outputs | python3 -c "
import json, sys
print(*[f\"{o['rect']['width']}x{o['rect']['height']}\" for o in json.load(sys.stdin) if o['name'] == 'HEADLESS-2'])")
[ "$ws_rect" = 820x615 ] && [ "$out_rect" = 820x615 ] && echo "ok: tiles cover a 1024x768 output at scale 1.25" ||
    echo "FAIL: workspace $ws_rect on an output of $out_rect at scale 1.25, want 820x615"
$M 'focus output HEADLESS-2' >/dev/null
WAYLAND_DEBUG=client /src/target/debug/ri3-nagbar -m scaled 2>"$E/scaled-bar.log" &
bar=$!
sleep 0.7
grep -Eq 'zwlr_layer_surface_v1.*configure\([0-9]+, 820,' "$E/scaled-bar.log" &&
    echo "ok: layer spans the logical width" || echo "FAIL: expected a layer width of 820"
kill "$bar"
$M reload >/dev/null; sleep 0.5

# A monitor that is plugged in while the session is locked: black, then the locker's surface; never the desktop.
rm -f /tmp/ri3-unlock-outputs
wlr-randr --output HEADLESS-2 --off
/src/target/debug/examples/test_client lock /tmp/ri3-unlock-outputs >/dev/null &
sleep 1
wlr-randr --output HEADLESS-2 --on
sleep 0.5
for o in HEADLESS-1 HEADLESS-2; do
    grim -o $o "$E/outputs-locked-$o.png"; echo "locked $o: $($P "$E/outputs-locked-$o.png")"
done
touch /tmp/ri3-unlock-outputs; sleep 0.5; rm -f /tmp/ri3-unlock-outputs
$M exit >/dev/null
