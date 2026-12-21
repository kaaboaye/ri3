#!/bin/sh
# Borders and titles are kept from frame to frame while their layout, colors, font and icons stay the same
# (`render::Drawn`): a window that keeps drawing new pictures (a key typed, a clock) does not have them placed anew. They
# still follow what changes them without a new layout: a reload that changes only colors, an icon that was looked up
# after its titlebar was drawn. Needs decorations.config.
M=/src/target/debug/ri3-msg
SHOT=/src/target/e2e/decorations.png
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
shot() { sleep 0.4; /src/target/debug/ri3-agent user-screenshot -o "${1:-$SHOT}" >/dev/null; }
pixel() { python3 /src/tests/e2e/png.py $SHOT "$1" "$2"; }
# The pixels of the middle window's titlebar where its icon goes and its title begins.
icon_area() {
    python3 -c 'import sys; sys.path.insert(0, "/src/tests/e2e"); import png
w, h, bpp, rows = png.read(sys.argv[1])
print(bytes(b"".join(bytes(rows[y][430 * bpp : 520 * bpp]) for y in range(1, 18))).hex()[:64], sum(sum(rows[y][430 * bpp : 520 * bpp]) for y in range(1, 18)))' "$1"
}
colors() { # focused background, unfocused background
    printf 'client.focused #000000 #%s #ffffff #000000 #000000\nclient.unfocused #000000 #%s #888888 #000000 #000000\n' \
        "$1" "$2" >"$XDG_RUNTIME_DIR/decorations-colors.config"
    $M reload >/dev/null
}

colors 00aa00 0000aa
# Three windows side by side, each with a titlebar: a still one, a terminal with an icon of its app, and one that has
# the focus and draws a small picture 30 times a second all along.
/src/target/debug/examples/protocols_client alpha left 100 >/dev/null 2>&1 &
sleep 0.5
foot -T middle sh -c 'exec sleep 60' &
sleep 1
/src/target/debug/examples/protocols_client small right 30 100000 >/dev/null 2>&1 &
sleep 1
shot
check "the focused title" "$(pixel 1260 3)" 00aa00
check "an unfocused title" "$(pixel 400 3)" 0000aa

colors aa0000 aaaa00
shot
check "the focused title after a reload with other colors" "$(pixel 1260 3)" aa0000
check "an unfocused title after it" "$(pixel 400 3)" aaaa00

# The icon is looked up once the titlebar asks for it, and comes a moment later: the titlebar is drawn again then.
shot /src/target/e2e/decorations-before.png
$M '[title="^middle$"] title_window_icon yes' >/dev/null
sleep 1
shot
if [ "$(icon_area $SHOT)" != "$(icon_area /src/target/e2e/decorations-before.png)" ]; then
    echo "ok   the terminal's icon shows in its titlebar"
else
    echo "FAIL the terminal's icon does not show in its titlebar"
    fails=$((fails + 1))
fi

$M '[title="^left$"] focus' >/dev/null
shot
check "the focus moved: the left title" "$(pixel 400 3)" aa0000
check "and the right one" "$(pixel 1260 3)" aaaa00

pkill -f 'protocols_client (alpha left|small right)'
pkill -f 'foot -T middle'
[ $fails -eq 0 ] && echo "all decorations checks passed"
$M exit >/dev/null 2>&1
