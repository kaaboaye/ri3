#!/bin/sh
# Monitor setup: `output` lines with a fractional scale and a rotation (outputs.config), then changes through
# wlr-output-management if wlr-randr is installed, undone by a reload.
M=/src/target/debug/ri3-msg
outputs() { $M -t get_outputs | python3 -c "import json,sys; [print(' ', o['name'], o['rect']) for o in json.load(sys.stdin)]"; }
foot -T one sh -c 'echo drawn at scale 1.5; sleep 60' & sleep 1
echo "from the config:"; outputs
/src/target/debug/ri3-agent user-screenshot -o /src/target/e2e/outputs.png >/dev/null
if command -v wlr-randr >/dev/null; then
    wlr-randr --output HEADLESS-2 --scale 2 --transform normal --pos 0,720; echo "wlr-randr exit $?"
    echo "after wlr-randr:"; outputs
    $M reload >/dev/null; sleep 0.5
    echo "after reload:"; outputs
else
    echo "wlr-randr is not installed, skipping wlr-output-management"
fi
$M exit >/dev/null
