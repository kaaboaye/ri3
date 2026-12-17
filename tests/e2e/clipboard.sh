#!/bin/sh
# Clipboard tools without a focused window (wlr/ext-data-control): wl-copy, wl-paste, a `wl-paste --watch`
# clipboard manager, the primary selection.
E=/src/target/e2e
rm -f $E/clip-*
wl-paste --watch sh -c "cat >> $E/clip-watch.txt; echo >> $E/clip-watch.txt" &
WATCH=$!
sleep 0.5
echo "first copy" | wl-copy; sleep 0.3
echo "paste: $(wl-paste)"
wl-copy "second copy"; sleep 0.3
wl-copy --primary "primary text"; sleep 0.3
echo "paste: $(wl-paste) / primary: $(wl-paste --primary)"
kill $WATCH
echo "watcher saw: $(grep -v '^$' $E/clip-watch.txt | tr '\n' '|')"
echo "protocol globals:"
wayland-info 2>/dev/null | grep -o "interface: '[a-z_0-9]*'" | sed "s/interface: //; s/'//g" | sort | grep -E \
    'session_lock|idle|data_control|screencopy|image_c|output_power|activation|cursor_shape|pointer_constraints|relative_pointer|presentation|single_pixel|foreign|toplevel_icon|kde_kwin_server|zxdg_.xporter' \
    | tr '\n' ' '; echo
/src/target/debug/ri3-msg exit >/dev/null
