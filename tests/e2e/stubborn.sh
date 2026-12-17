#!/bin/sh
# Clients that do not take no for an answer must not keep ri3 (and ri3-session) busy.
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
check "a client that insists on its own titlebar" "$(/src/target/debug/examples/stubborn)" \
    "told 1 times by KDE's protocol, 1 times by xdg-decoration"
echo "== $fails failures"
/src/target/debug/ri3-msg exit >/dev/null
