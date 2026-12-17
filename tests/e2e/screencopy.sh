#!/bin/sh
# Screenshots for clients: grim (ext-image-copy-capture, wlr-screencopy as fallback), whole output, one
# output, a region, one selected with slurp, and the same picture as ri3's own screenshot. Runs as an agent
# session (`--agent screencopy`) so slurp's drag can be injected.
P="python3 /src/tests/e2e/png.py"
E=/src/target/e2e
rm -f $E/grim-*
foot -T grim-me sh -c 'echo screen copy; sleep 30' &
sleep 1.5
/src/target/debug/ri3-agent user-screenshot -o $E/grim-ri3.png >/dev/null
grim $E/grim-full.png && echo "full: $($P $E/grim-full.png)"
echo "ri3:  $($P $E/grim-ri3.png)"
grim -o HEADLESS-1 $E/grim-output.png && echo "output: $($P $E/grim-output.png)"
grim -g "10,20 300x200" $E/grim-region.png && echo "region: $($P $E/grim-region.png)"
slurp > $E/grim-slurp.txt & # a region selected with the mouse
sleep 0.5
/src/target/debug/ri3-agent --session screencopy left_click_drag 100 100 260 220 >/dev/null
sleep 0.5
grim -g "$(cat $E/grim-slurp.txt)" $E/grim-slurp.png && echo "slurp: $(cat $E/grim-slurp.txt) -> $($P $E/grim-slurp.png)"
echo "same pixel as ri3's screenshot at 15,25: $($P $E/grim-full.png 15 25) $($P $E/grim-ri3.png 15 25)"
echo "region starts there: $($P $E/grim-region.png 5 5)"
echo "wlr-screencopy on a still screen: copy_with_damage waits after the first frame:"
timeout 1 /src/target/debug/examples/test_client wlr-shot 3 | sed 's/after [0-9]* ms//; s/^/  /'
weston-simple-shm >/dev/null 2>&1 &
sleep 1
echo "with an animated window it follows the output's frames:"
/src/target/debug/examples/test_client wlr-shot 60 | tail -1 | sed 's/^/  60th /'
/src/target/debug/ri3-msg exit >/dev/null
