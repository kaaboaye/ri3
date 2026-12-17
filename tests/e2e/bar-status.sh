#!/bin/sh
# status_command of tests/e2e/bar-agent.config: one status line using the i3bar protocol's block options, then
# every click event the bar writes back goes to target/e2e/bar-clicks.log.
echo '{"version": 1, "click_events": true}'
echo '['
echo '[{"name":"plain","full_text":"plain"},'\
'{"name":"color","full_text":"green","color":"#00ff00"},'\
'{"name":"urgent","full_text":"urgent","urgent":true},'\
'{"name":"boxed","full_text":"bg+border","background":"#285577","border":"#ffffff"},'\
'{"name":"wide","full_text":"centered","min_width":120,"align":"center","border":"#ff0000","border_top":0,"border_bottom":0},'\
'{"name":"markup","full_text":"<b>bold</b> <i>italic</i> <span color=\"#ffaa00\">span</span>","markup":"pango"},'\
'{"name":"tight","full_text":"no","separator":false,"separator_block_width":0},'\
'{"name":"tight2","full_text":"sep"},'\
'{"name":"clickme","instance":"right","full_text":"click me"}]'
exec cat > /src/target/e2e/bar-clicks.log
