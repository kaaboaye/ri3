#!/bin/sh
# A process on the private session bus must not call the portal backend in place of xdg-desktop-portal.
set -eu
backend=org.freedesktop.impl.portal.desktop.ri3
object=/org/freedesktop/portal/desktop
request=/org/freedesktop/portal/desktop/request/1_999/direct
session=/org/freedesktop/portal/desktop/session/1_999/direct
shortcut_session=/org/freedesktop/portal/desktop/session/1_999/shortcuts

gdbus wait --session --timeout 10 "$backend"
denied() { # description method arguments…
    description=$1 method=$2
    shift 2
    if result=$(gdbus call --session -d "$backend" -o "$object" -m "$method" "$@" 2>&1); then
        echo "FAIL $description: backend accepted direct call: $result"
        exit 1
    fi
    case "$result" in
        *org.freedesktop.DBus.Error.AccessDenied*) echo "ok   $description: AccessDenied" ;;
        *) echo "FAIL $description: expected AccessDenied, got: $result"; exit 1 ;;
    esac
}

denied 'screenshot without consent' org.freedesktop.impl.portal.Screenshot.Screenshot \
    "$request" org.ri3.Untrusted '' "{'permission_store_checked': <true>}"
denied 'create a screencast session' org.freedesktop.impl.portal.ScreenCast.CreateSession \
    "$request" "$session" org.ri3.Untrusted '{}'
denied 'forged screencast restore_data' org.freedesktop.impl.portal.ScreenCast.SelectSources \
    "$request" "$session" org.ri3.Untrusted \
    "{'restore_data': <('ri3', uint32 1, <'{\"kind\":\"output\",\"output\":\"HEADLESS-1\"}'>)>}"
denied 'start a screencast without consent' org.freedesktop.impl.portal.ScreenCast.Start \
    "$request" "$session" org.ri3.Untrusted '' '{}'
denied 'create a shortcuts session under another app ID' org.freedesktop.impl.portal.GlobalShortcuts.CreateSession \
    "$request" "$shortcut_session" org.ri3.Bound '{}'
denied 'bind another app shortcut' org.freedesktop.impl.portal.GlobalShortcuts.BindShortcuts \
    "$request" "$shortcut_session" "[('talk', {'description': <'Talk'>})]" '' '{}'
