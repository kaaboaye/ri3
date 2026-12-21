#!/bin/sh
# Surfaces are told their output's scale (`wp-fractional-scale`) at each layout only where it may have changed
# (`update_surface_scales`). A surface on no window is told the first output's (HEADLESS-1 at 1.5: 180); once it is a
# subsurface of a window on HEADLESS-2 (scale 1: 120), the next layout tells it that one, also where a layout that told
# everything came between the surface and the subsurface.
M=/src/target/debug/ri3-msg
C=/src/target/debug/examples/protocols_client
E=/src/target/e2e
$M 'focus output HEADLESS-2' >/dev/null
mkfifo "$XDG_RUNTIME_DIR/scales-in"
$C scale scaled <"$XDG_RUNTIME_DIR/scales-in" >"$E/scales.out" 2>&1 &
exec 3>"$XDG_RUNTIME_DIR/scales-in"
sleep 1
told() { grep "^fraction $1 " "$E/scales.out" | tail -1 | cut -d' ' -f3; }
[ "$(told window)" = 120 ] && echo "ok: the window on HEADLESS-2 is told 120" ||
    echo "FAIL: the window was told '$(told window)', want 120: $(tr '\n' ' ' <"$E/scales.out")"
echo surface >&3; sleep 0.3
[ "$(told subsurface)" = 180 ] && echo "ok: a surface on no window is told the first output's 180" ||
    echo "FAIL: the surface on no window was told '$(told subsurface)', want 180"
# A layout: what was new is told, and from then on only what changes.
$M 'border pixel 2' >/dev/null; sleep 0.3
echo subsurface >&3; sleep 0.3
$M 'border normal' >/dev/null; sleep 0.5
[ "$(told subsurface)" = 120 ] && echo "ok: as a subsurface of the window it is told 120" ||
    echo "FAIL: the subsurface was told '$(told subsurface)', want 120: $(tr '\n' ' ' <"$E/scales.out")"
exec 3>&-
$M exit >/dev/null
