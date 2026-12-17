#!/bin/sh
# ri3-nagbar the way i3 configs and ri3 use it: the bar for a broken config with its "edit config" button (which
# opens a terminal with $EDITOR, and reloads), the one for a binding that is not a command, and the exit binding of
# i3's default config, which finds ri3's programs as i3-nagbar and i3-msg. Runs as an agent session
# (`--agent nagbar`) so clicks can be injected, with EDITOR=nagbar-editor.sh.
A="/src/target/debug/ri3-agent --session nagbar"
M=/src/target/debug/ri3-msg
P="python3 /src/tests/e2e/png.py"
E=/src/target/e2e
shot() { /src/target/debug/ri3-agent user-screenshot -o $E/nagbar-$1.png >/dev/null; }
# What the top of the screen is, and where the workspace starts below it.
state() {
    shot "$1"
    case $($P $E/nagbar-$1.png 2 1) in
        900000) bar="red bar" ;;
        ffa800) bar="yellow bar" ;;
        *) bar="no bar" ;;
    esac
    y=$($M -t get_workspaces | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["rect"]["y"])')
    echo "$2: $bar, workspace at y=$y"
}
wait_for() { i=0; while [ $i -lt 50 ]; do eval "$1" && return 0; sleep 0.1; i=$((i + 1)); done; echo "FAIL: waited in vain for: $1"; }
bar_color() { shot poll; $P $E/nagbar-poll.png 2 1; }
# Clicks the leftmost button of the given border color.
click_button() { x=$($P $E/nagbar-$1.png row 2 "$2"); $A left_click $((x + 8)) 16 >/dev/null; }

foot -T app sh -c 'sleep 60' &
wait_for '[ "$(bar_color)" = 900000 ]'
state broken "config with an error"
echo "i3-msg is $(basename "$(readlink -f "$(command -v i3-msg)")"), i3lock is $(basename "$(readlink -f "$(command -v i3lock)")")"

# "show errors" is left of "edit config"; the pager is cat, which leaves its output in the terminal.
PAGES=$E/nagbar-pager.txt
rm -f $PAGES $E/nagbar-editor.txt
click_button broken d92424
wait_for '[ -s '$PAGES' ]'
echo "show errors: $(grep -c 'Line   2: frobnicate' $PAGES) line(s) with the mistake"
# The next button to the right: skip the first one's width (11 characters and borders).
x=$($P $E/nagbar-broken.png row 2 d92424)
$A left_click $((x + 11 * 8 + 12 + 20 + 8)) 16 >/dev/null
wait_for '[ -s '$E/nagbar-editor.txt' ]'
echo "edit config opened: $(cat $E/nagbar-editor.txt)"
wait_for '[ "$(bar_color)" != 900000 ]'
state fixed "after the editor fixed it and i3-msg reload"
echo "the fix is loaded: marks $($M 'mark fixed' | grep -c true)"

$A key super+x >/dev/null
wait_for '[ "$(bar_color)" = 900000 ]'
state command "a binding that is no command"
# The X at the right end.
$A left_click 1268 16 >/dev/null
wait_for '[ "$(bar_color)" != 900000 ]'
state closed "closed with X"

$A key super+shift+e >/dev/null
wait_for '[ "$(bar_color)" = ffa800 ]'
state exit "exit binding"
click_button exit ab7100
wait_for '! $M -t get_version >/dev/null 2>&1'
