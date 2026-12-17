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
/src/target/debug/ri3-msg exit >/dev/null
