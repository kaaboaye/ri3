#!/bin/sh
# ri3's controls at the end of the bar and their panel, with real PipeWire and WirePlumber and pretended other services (see
# with-services.sh): volumes, devices, apps, Wi-Fi with its password, pairing, Tailscale without the right to change it, and
# the session, with the pointer and with the keyboard. Runs as an agent session. Screenshots: target/e2e/controls-*.png.
A="/src/target/debug/ri3-agent --session controls"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
fails=0
# Waits until a command prints what it should.
check() { # NAME WANTED COMMAND…
    name=$1 want=$2
    shift 2
    for _ in $(seq 60); do
        got=$("$@")
        [ "$got" = "$want" ] && echo "ok   $name: $got" && return
        sleep 0.1
    done
    echo "FAIL $name: got '$got', want '$want'"
    fails=$((fails + 1))
}
shot() { $A screenshot -o "$E/controls-$1.png" >/dev/null; }
pixel() { shot now; python3 /src/tests/e2e/png.py $E/controls-now.png "$1" "$2"; }
keys() { for key in "$@"; do $A key "$key" >/dev/null; done; }
volume() { wpctl get-volume "$1" | sed 's/Volume: //'; }
default() { wpctl inspect "$1" | sed -n 's/.*node.name = "\(.*\)"/\1/p'; }
# The last of the calls the pretended services got, without what the controls do by themselves.
called() { grep -vE "Discovery|^pkexec" "$SERVICES/calls" | tail -n "${1:-1}" | tr '\n' ';' | sed 's/;$//'; }
desktop() { $M -t desktop | jq -c "$1"; }
do_() { echo "$*" >"$SERVICES/do"; }
# The panel's top left corner: its border while it is open. It grows with what is folded out.
opened() { # PNG rows that have the border's color at the panel's left edge
    shot now
    [ "$(python3 /src/tests/e2e/png.py $E/controls-now.png 838 690)" = f91880 ] && echo open || echo closed
}
open_panel() { $M -q bar controls open; check "the panel" open opened; }
close_panel() { $M -q bar controls close; check "closed" closed opened; }
# Goes down N rows from the output in use, where the keyboard starts.
down() { for _ in $(seq "$1"); do keys Down; done; }
# The volume is at the very end, what comes and goes left of it.
SPEAKER=1241 MIC=1195 BAR=708

background=1a1a1a accent=f91880
check "the volume at the end of the bar" $accent pixel 1220 708
shot bar

echo "== volume on the bar"
check "as loud as it was" 1.00 volume @DEFAULT_SINK@
$A scroll $SPEAKER $BAR down 5 >/dev/null
check "the wheel turns it down" 0.90 volume @DEFAULT_SINK@
$A scroll $SPEAKER $BAR up 20 >/dev/null
check "and up, not over 100%" 1.00 volume @DEFAULT_SINK@
$A middle_click $SPEAKER $BAR >/dev/null
check "a middle click mutes" "1.00 [MUTED]" volume @DEFAULT_SINK@
$A scroll $SPEAKER $BAR down 1 >/dev/null
check "turning it unmutes" 0.98 volume @DEFAULT_SINK@
# The clock ends where the button begins: its left end tells how much is in there.
clock() {
    shot now
    python3 - <<END
import sys
sys.path.insert(0, "/src/tests/e2e")
import png
_, _, bpp, rows = png.read("$E/controls-now.png")
pink = bytes.fromhex("$accent")
print(next((x for x in range(900, 1280) if any(rows[y][x * bpp : x * bpp + 3] == pink for y in range(702, 714))), -1))
END
}
ALONE=1074 # only the volume: nothing is connected or listening, and the cable works
BESIDE=$((ALONE - 27)) # one symbol beside it
check "nothing beside the volume while there is nothing to tell" $ALONE clock
wpctl set-mute @DEFAULT_SOURCE@ 1
check "a muted microphone shows" $BESIDE clock
shot muted
$A middle_click $MIC $BAR >/dev/null
check "a middle click on it unmutes" 1.00 volume @DEFAULT_SOURCE@
check "and it is gone" $ALONE clock

echo "== devices"
$A left_click $SPEAKER $BAR >/dev/null
check "a click opens the panel" open opened
shot panel
close_panel
open_panel
check "the monitor is in use" monitor default @DEFAULT_SINK@
keys Down Return
check "Enter on the next one uses it" card default @DEFAULT_SINK@
keys Left Left
check "the arrows change its volume" 0.90 volume @DEFAULT_SINK@
keys space
check "space mutes it" "0.90 [MUTED]" volume @DEFAULT_SINK@
keys space Up Return
check "back to the monitor" monitor default @DEFAULT_SINK@
check "the card keeps its volume" 0.90 volume "$(wpctl status | sed -n 's/.* \([0-9]*\)\. Sound BlasterX G1.*/\1/p')"
# The slider of the output in use: dragged from its end to the middle and beyond the left edge.
$A left_click_drag 1214 454 1160 454 >/dev/null
check "dragging the slider" yes sh -c 'wpctl get-volume @DEFAULT_SINK@ | grep -qE "0\.[3-7]" && echo yes'
$A left_click_drag 1160 454 900 454 >/dev/null
check "to silence" 0.00 volume @DEFAULT_SINK@
keys Escape
check "Escape closes it" closed opened
wpctl set-volume @DEFAULT_SINK@ 1.3
open_panel
shot louder
keys Right
check "louder than 100% stays" 1.30 volume @DEFAULT_SINK@
keys Left
check "and comes down" 1.25 volume @DEFAULT_SINK@
wpctl set-volume @DEFAULT_SINK@ 0.5
close_panel

echo "== apps"
python3 -c '
import wave; w = wave.open("'"$SERVICES"'/silence.wav", "w"); w.setparams((2, 2, 48000, 0, "NONE", "")); w.writeframes(bytes(48000 * 4 * 120))'
pw-cat --playback -P '{ application.name = "Player", media.name = "A song" }' "$SERVICES/silence.wav" &
player=$!
pw-cat --record --target webcam -P '{ application.name = "Caller" }' "$SERVICES/recorded.wav" &
caller=$!
check "the microphone is in use" $accent pixel $((MIC - 10)) 700
open_panel
shot apps
stream() { wpctl status | sed -n '/Streams:/,/Video/p' | grep -A3 "Player" | grep -o '> [^:]*' | sort -u | tr -d '\n'; }
check "it plays on the default output" "> LG HDR 4K" stream
# Outputs, input, the app: fold it out and choose the second output.
down 3
keys Left Left
check "the app's own volume" 0.90 volume "$(wpctl status | sed -n 's/.* \([0-9]*\)\. Player.*/\1/p')"
keys Return
shot route
keys Down Down Down Return
check "the app moves to the card" "> Sound BlasterX G1" stream
keys Up Up Return
check "and back to the default" "> LG HDR 4K" stream
kill $player $caller
sleep 0.5
shot stopped
close_panel
check "nobody listens any more" $background pixel $((MIC - 10)) 700

echo "== muting when headphones disconnect"
muting() { wpctl settings device.routes.mute-on-alsa-playback-removed | sed -n 's/^Value: \([a-z]*\).*/\1/p'; }
check "off by default" false muting
open_panel
keys Up Return
shot outputs
down 3
keys space
check "the checkbox turns it on" true muting
check "also for the next WirePlumber" true sh -c 'pw-metadata -n persistent-sm-settings | sed -n "s/.*alsa-playback-removed. value:.\([a-z]*\).*/\1/p"'
keys space
check "and off" false muting
close_panel

echo "== Wi-Fi"
open_panel
down 3
keys Return
sleep 0.2
shot ethernet
close_panel
do_ unplug
check "no connection shows on the bar" $BESIDE clock
shot offline
$A left_click $MIC $BAR >/dev/null
check "a click on it opens the same panel" open opened
$A left_click $SPEAKER $BAR >/dev/null
check "and one anywhere on the button closes it" closed opened
open_panel
# The other output, the input, Wi-Fi: Ethernet without a cable has nothing to do.
down 3
keys space
check "space switches Wi-Fi off" "set /org/freedesktop/NetworkManager WirelessEnabled 0" called
keys space
check "and on" "set /org/freedesktop/NetworkManager WirelessEnabled 1" called
keys Return
sleep 0.3
shot wifi
keys Down Return
check "a saved network" "activate Home" called
sleep 0.8
shot connected
keys Return
check "a click on it again disconnects" disconnect called
keys Down Down Return
sleep 0.2
$A type "wrong password" >/dev/null
shot password
keys Return
check "a wrong password is not kept" "add Neighbour wrong password wpa-psk;delete Neighbour" called 2
sleep 0.3
shot wrong
keys Return
$A type "secretsecre" >/dev/null
keys t Return
check "the right one" "add Neighbour secretsecret wpa-psk" called
sleep 0.8
keys Up
shot new
close_panel
do_ plug
do_ portal on
open_panel
shot portal
close_panel
do_ portal off

echo "== Bluetooth"
open_panel
# Outputs 2, input 1, Ethernet, Wi-Fi, Bluetooth.
down 5
keys Return
sleep 0.2
# The last rows are the buttons and Tailscale, above them the one to pair, above it the headphones.
$A left_click 950 591 >/dev/null
check "a click connects" "connect /org/bluez/hci0/dev_1" called
sleep 0.3
shot headphones
$A left_click 950 618 >/dev/null
do_ stranger Gamepad
sleep 0.5
shot stranger
$A left_click 950 618 >/dev/null
sleep 0.5
shot question
# Yes is the button at the right, right above Tailscale.
$A left_click 1160 616 >/dev/null
check "paired after the question" yes sh -c "grep -q '^paired' $SERVICES/calls && echo yes"
check "connected devices show on the bar" $BESIDE clock
shot bluetooth
check "and connected" yes sh -c "grep -q '^connect .*dev_[0-9][0-9]' $SERVICES/calls && echo yes"
close_panel
check "looking for devices ends with the panel" StopDiscovery sh -c "grep Discovery $SERVICES/calls | tail -n 1"

echo "== Tailscale"
# Outputs 2, input 1, Ethernet, Wi-Fi, Bluetooth, Tailscale.
open_panel
down 6
keys space
sleep 0.2
shot tailscale
echo cancel >"$SERVICES/pkexec-says"
keys Down Return
check "the panel makes room for the password window" closed opened
check "asked for once" "pkexec --disable-internal-agent $SERVICES/bin/tailscale down" sh -c "grep ^pkexec $SERVICES/calls | tail -n 1"
echo yes >"$SERVICES/pkexec-says"
open_panel
down 6
keys space Down Return
check "allowed once" "tailscale state Stopped" called
open_panel
down 6
keys space Down Right Return
check "allowed for good, and connected" "tailscale operator dev;tailscale state Running" called 2
open_panel
down 6
keys space
check "then the switch just works" "tailscale state Stopped" called
keys Return
sleep 0.2
shot allowed
keys Down space
check "the right can be given back" "tailscale operator " called
close_panel
echo none >"$SERVICES/pkexec-says"
open_panel
down 6
keys space Down Return
sleep 0.5
check "without a password window it says what to do" open opened
shot no-agent
close_panel
open_panel
down 6
keys space
shot asked-again
close_panel

echo "== the session"
open_panel
# Around the top: the heading of the outputs, then the last row.
keys Up Up
sleep 0.1
keys Return
check "stay awake" true desktop .stay_awake
shot awake
keys Return
check "and not" false desktop .stay_awake
keys Right Right Return
sleep 0.2
keys Down Right Right Right Return
sleep 0.2
shot power
check "power off asks first" no sh -c "grep -q PowerOff $SERVICES/calls && echo yes || echo no"
keys Return
check "and then does it" "logind PowerOff" called
check "the panel is gone" closed opened
open_panel
keys Up Up Right Return
check "lock" "logind Lock" called

echo "== with commands and the config"
applet() { timeout 3 nm-applet "$@" 2>&1 | grep -c "the bar has network controls"; }
check "nm-applet is not needed" 1 applet
check "unless asked for" 0 applet --indicator
$M -q bar controls toggle
check "toggle opens it" open opened
$M -q bar controls toggle
check "and closes it" closed opened
open_panel
$A left_click 300 300 >/dev/null
check "a click elsewhere closes it" closed opened
$M -q stay_awake enable
check "stay_awake" true desktop .stay_awake
$M -q "night_light enable 3000"
check "night_light" 3000 desktop .night_light
$M -q night_light disable
check "off" null desktop .night_light
check "no monitor here has other colors" false desktop .has_night_light

# A fullscreen window hides the bar, but not when its panel is asked for.
foot -F -o colors-dark.background=00aa00 sleep 1000 &
terminal=$!
check "a fullscreen window" 00aa00 pixel 1100 708
open_panel
shot fullscreen
check "the bar is in front with its panel" $background pixel 1100 700
keys Right Escape
check "and behind it again" 00aa00 pixel 1100 708
kill $terminal

echo "== PipeWire goes away and comes back"
# Only its own: other scenarios run beside this one.
kill $(cat "$SERVICES/pipewire.pids")
# Bluetooth stays there, the network takes the place of the volume (72 pixels): something has to open the panel.
check "its symbols go" $((BESIDE + 72 - 27)) clock
"$SERVICES/start-pipewire"
check "and are back" $BESIDE clock
sleep 0.5
wpctl set-volume @DEFAULT_SINK@ 0.6
sleep 0.3
$A scroll $SPEAKER $BAR down 1 >/dev/null
check "and work" 0.58 volume @DEFAULT_SINK@

echo "$fails failure(s)"
$M -q exit
