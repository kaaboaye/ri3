#!/bin/sh
# Makes DIR/page.html: a page with a video like YouTube's, for fullscreen.sh and the virtual machine. The player, not
# the video itself, goes fullscreen by the key `f` and by a button; the title tells what the page sees, such as
# `fullscreen 1280x720 playing`, or `page without tabs playing` if the browser is fullscreen without the page. The video
# is blue with a red ball.
#   video-page.sh DIR
set -e
gst-launch-1.0 -q videotestsrc num-buffers=90 pattern=ball background-color=0xff0000aa foreground-color=0xffff0000 \
    ! video/x-raw,width=640,height=360,framerate=30/1 ! vp8enc deadline=1 ! webmmux ! filesink "location=$1/video.webm"
cat >"$1/page.html" <<'HTML'
<title>loading</title>
<style>
  body { margin: 0; background: #ffffff }
  #player { position: relative; width: 320px; height: 180px; background: #000000 }
  #player:fullscreen { width: 100%; height: 100% }
  video { width: 100%; height: 100% }
  button { position: absolute; left: 0; bottom: 0; width: 160px; height: 60px }
</style>
<div id=player><video src=video.webm muted loop autoplay></video><button></button></div>
<script>
const player = document.querySelector('#player'), video = document.querySelector('video')
const toggle = () => document.fullscreenElement ? document.exitFullscreen() : player.requestFullscreen()
document.querySelector('button').onclick = toggle
onkeydown = event => { if (event.key == 'f') toggle() }
let last = 0
// Chromium drops clicks that come before the page was drawn.
onload = () => setInterval(() => {
  // Chromium shows no tabs and toolbar in its own fullscreen, also when the page did not ask for it.
  const size = document.fullscreenElement ? 'fullscreen ' + innerWidth + 'x' + innerHeight
    : innerHeight < outerHeight ? 'page' : 'page without tabs'
  document.title = size + (video.currentTime != last ? ' playing' : ' stuck')
  last = video.currentTime
}, 200)
</script>
HTML
