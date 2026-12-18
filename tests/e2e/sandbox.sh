#!/bin/sh
# Apps in a sandbox (Flatpak's security-context): what they see of the desktop, what the config allows them, that the
# socket goes when the sandbox closes it, and (under ri3-session) that it and its apps stay over a restart. The client
# that makes the socket is crates/ri3-bar/examples/protocols_client.rs `sandbox`; wayland-info looks.
M=/src/target/debug/ri3-msg
P=/src/target/debug/examples/protocols_client
DIR=$(mktemp -d /tmp/ri3-sandbox.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
# The globals a client sees on a socket.
globals() { WAYLAND_DISPLAY="$1" timeout 5 wayland-info 2>/dev/null | sed -n "s/.*interface: '\([a-z0-9_]*\)'.*/\1/p" | sort -u; }
PRIVILEGED="zwlr_screencopy_manager_v1 ext_image_copy_capture_manager_v1 ext_output_image_capture_source_manager_v1
ext_foreign_toplevel_image_capture_source_manager_v1 zwlr_data_control_manager_v1 ext_data_control_manager_v1
zwlr_foreign_toplevel_manager_v1 ext_foreign_toplevel_list_v1 ext_workspace_manager_v1 zwlr_output_manager_v1
zwlr_output_power_manager_v1 zwlr_gamma_control_manager_v1 zwp_virtual_keyboard_manager_v1
zwlr_virtual_pointer_manager_v1 zwp_input_method_manager_v2 ext_session_lock_manager_v1 zwlr_layer_shell_v1
wp_security_context_manager_v1"
seen() { # socket: which of the privileged globals are there
    globals "$1" >"$DIR/globals"
    for g in $PRIVILEGED; do grep -qx "$g" "$DIR/globals" && printf '%s ' "$g"; done
    echo
}
sandbox() { # app socket: a sandbox that stays until its stdin closes
    mkfifo "$DIR/$1.in"
    $P sandbox "$1" "$2" <"$DIR/$1.in" >"$DIR/$1.out" &
    exec 4>"$DIR/$1.in"
    for _ in $(seq 50); do grep -q listening "$DIR/$1.out" 2>/dev/null && return; sleep 0.1; done
}

check "the user's apps see all of it" "$(seen "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" | wc -w)" "$(echo $PRIVILEGED | wc -w)"
sandbox org.example.App "$DIR/app.sock"
exec 5>&4
check "an app in a sandbox sees none of it" "$(seen "$DIR/app.sock")" ""
check "but what it needs for its windows" "$(globals "$DIR/app.sock" | grep -cx 'xdg_wm_base\|wl_seat\|wp_viewporter\|zwp_text_input_manager_v3\|zwp_keyboard_shortcuts_inhibit_manager_v1')" 5
sandbox org.example.Panel "$DIR/panel.sock"
check "one the config allows panels may have them" "$(seen "$DIR/panel.sock")" "zwlr_layer_shell_v1 "

# Under ri3-session the keeper listens on the socket: it and the apps on it stay over a restart, still in the sandbox.
if [ -n "$RI3_KEEPER_TEST" ]; then
    WAYLAND_DISPLAY="$DIR/app.sock" $P pointer sandboxed >/dev/null &
    for _ in $(seq 50); do $M -t get_tree | grep -q '"name":"sandboxed"' && break; sleep 0.1; done
    $M restart >/dev/null
    sleep 2
    check "a sandboxed window is back after a restart" "$($M -t get_tree | grep -c '"name":"sandboxed"')" 1
    check "and the sandbox still sees none of it" "$(seen "$DIR/app.sock")" ""
    pkill -f 'protocols_client pointer sandboxed'
fi

# The sandbox closes its socket: nobody takes connections there anymore.
exec 5>&- 4>&-
sleep 1
check "a closed sandbox takes no more apps" "$(WAYLAND_DISPLAY="$DIR/app.sock" timeout 3 wayland-info >/dev/null 2>&1 && echo connected || echo refused)" refused
rm -rf "$DIR"
[ $fails = 0 ] && echo "all checks passed"
$M exit >/dev/null
