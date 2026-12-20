#!/bin/sh
# An agent's program must not gain the host's privileged globals through a long process chain.
set -eu
agent=/src/target/debug/ri3-agent
out=/src/target/e2e
host=$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY
# Every global that can see or change another app, the monitor, or an agent's own session.
privileged='zwlr_screencopy_manager_v1 ext_image_copy_capture_manager_v1
ext_output_image_capture_source_manager_v1 ext_foreign_toplevel_image_capture_source_manager_v1
zwlr_data_control_manager_v1 ext_data_control_manager_v1 zwlr_foreign_toplevel_manager_v1
ext_foreign_toplevel_list_v1 ext_workspace_manager_v1 zwlr_output_manager_v1
zwlr_output_power_manager_v1 zwlr_gamma_control_manager_v1 zwp_virtual_keyboard_manager_v1
zwlr_virtual_pointer_manager_v1 zwp_input_method_manager_v2 ext_session_lock_manager_v1
zwlr_layer_shell_v1 wp_security_context_manager_v1 xdg_session_manager_v1'
$agent session start security-probe >/dev/null
trap '$agent session stop security-probe >/dev/null 2>&1 || :; /src/target/debug/ri3-msg -q exit >/dev/null 2>&1 || :' EXIT
for depth in 0 65; do
    file=$out/agent-origin-$depth.txt
    rm -f "$file"
    $agent --session security-probe launch \
        "python3 /src/tests/e2e/agent-origin.py '$host' $depth '$file'" >/dev/null
    tries=0
    until [ -s "$file" ]; do
        tries=$((tries + 1))
        [ "$tries" -lt 100 ] || { echo "FAIL no probe output for depth $depth"; exit 1; }
        sleep 0.1
    done
    for global in $privileged; do
        if grep -q "interface: '$global'" "$file"; then
            echo "FAIL agent with $depth ancestors sees host $global"
            exit 1
        fi
    done
    echo "ok   agent with $depth ancestors sees no privileged host globals"
done
