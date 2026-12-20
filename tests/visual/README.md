What a change to ri3 looks like, frame by frame: every operation of `tests/perf/latency.py` is recorded and checked for
glitches (about four minutes):

    ./dev cargo build --release --workspace --bins
    ./dev tests/visual/record.py                                all scenarios, into target/visual/TIME
    ./dev tests/visual/record.py --scenarios x11,slow --rounds 3
    ./dev tests/visual/record.py --before target/old            side by side with a ri3 built earlier
    ./dev tests/visual/record.py --mouse                        also the focus following the mouse, and a floating window dragged and resized with it (needs --examples)
    ./dev tests/visual/record.py --help

Run it after changes to rendering or to when things happen (frame scheduling, transactions), **and look at the sheets**:
the findings below point at places, they do not judge them.

## What happens

For each scenario a fresh ri3 runs headless under `ri3-session`, drawing with the CPU at 1920x1080, with a foot terminal
next to the window under test: a second foot, xfce4-terminal and gtk3-demo (GTK 3), Chromium, xterm and gtk3-demo on
X11 (through Xwayland; GTK says when it has drawn a new size), or one that takes 150 ms to draw a new size (`slow`, so ri3 shows the layout without waiting for it). The same
operations as in the latency benchmark are done one after another, and ri3 writes down every frame that differs from
the one before (`RI3_HEADLESS_RECORD=DIR` makes any headless, CPU-drawn ri3 do that, see
`crates/ri3/src/backend/record.rs`). No terminal has a black background: black on the screen is where ri3 drew nothing.

`xfce4-pair` puts two xfce4-terminal windows side by side, as in the latency benchmark. They share a process,
so drawing the window that loses focus can delay the one that gains it.

## What comes out

- `summary.txt` (printed, and as `summary.json`): for each operation the number of frames, the time from the command to
  the first change and to the last one (the finished picture), and the findings.
- `sheets/SCENARIO/NN-operation.png`: all frames of an operation, `start` being the picture the command found. Each has
  its time after the command and its number, findings framed in their color. With `--before`, both builds side by side.
- `SCENARIO.mp4` (`SCENARIO-before.mp4`): the whole session at the speed it happened, pauses cut to half a second, with
  the operation and the time below.
- `--frames` also saves each frame at full size in `frames/`, to look at details the sheets are too small for.
- `--keep` keeps the recordings (a few GB) so that `--analyze DIR` can go over them again.

## Findings

Frames are numbered from the command on. Places are `x,y WxH` in the screen's pixels.

- **FLASH** (red): an area shows ri3's background (`CLEAR_COLOR`) or black that was there neither before nor after. A
  window's place with nothing drawn in it.
- **STRETCHED** (magenta): stripes that neither the start nor the finished picture has: the last row or column of a
  window pulled over the place it has not drawn yet. Places narrower than 48 pixels, and stretched plain background (which
  looks like the window itself), are not reported.
- **FLICKER** (orange): an area changes and then shows again what it showed earlier in the operation (A, B, A). The frame
  named is the one that goes back.
- **between**: frames that are neither the start nor the finished picture. Not a fault in itself (a terminal draws its
  cursor a frame after the border changes), but every one is a moment the user sees something else, so know what it shows.
- **nothing changed**: the command made no frame.

`six quick keys` sends six commands that partly undo each other, so frames in between and flicker are expected there;
flashes and stretching are not.

Clients are part of the picture: an app that draws its window white first, adds its scrollbar a frame late or shows its
unfocused look before it learns it has the focus is reported too. Whether it is ri3's doing shows on the sheet.

## Reading the numbers

- Some glitches are races: a finding can show up in one run and not in the next of the same build. Before blaming a
  change, or calling it clean, record a few times or with `--rounds`.
- Times include the cost of recording (a few ms per frame) and are not a benchmark: use `tests/perf/latency.py`.
- `--before` needs a build that can record; an older one records nothing. Make it with
  `cp -r target/release target/old` before building the change.
- The GPU, real monitors and tearing are not covered: the frames are what the CPU renderer composed.

`./dev python3 tests/visual/test_analyze.py` checks the findings themselves.
