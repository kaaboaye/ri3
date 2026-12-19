# Working on ri3

Read [docs/development.md](docs/development.md) first: it holds the product decisions and the crate layout. Then [BOARD.md](BOARD.md): what is reported,
being worked on and next. Put every new report of the developer there at once, and keep it true in the same commit as the
work (subagents leave it to whoever merges their branch).

## Workflow
- Single developer, no PRs: commit small, tested steps straight to `main` and push.
- Build, test and run only inside the dev container: `./dev cargo build`, `./dev cargo test`.
  Never install packages on the host; add them to `docker/dev/Dockerfile` instead.
- Before a commit: `./dev tests/check.sh` (unit tests, clippy, e2e; about a minute). `./dev tests/e2e/run-all.sh NAME…`
  runs only those scenarios, as they run in the whole set. After changing anything about
  rendering also `./dev env RI3_E2E_BACKEND=headless-gpu tests/e2e/run-all.sh`, after changing the `udev` backend or
  `ri3-keeper` also `tests/vm/run.sh`.
- After changing anything about rendering or about when ri3 answers, also record `./dev tests/visual/record.py` and look
  at its sheets ([tests/visual/README.md](tests/visual/README.md)): no flashes, flicker or half-drawn windows that were
  not there before.
- After changing anything about drawing, input or frame timing, also `tests/perf/suite.sh --quick --check` (about 3
  minutes, in the VM): it fails when ri3 does more work than before, than i3, or than everyday things need (moving the
  mouse, typing, scrolling, switching workspaces; [tests/perf/README.md](tests/perf/README.md)). A scheduled agent runs
  the whole suite on `main` every day (`tests/perf/suite.sh --check`, about 25 minutes) and reports here what broke.
  What ri3 still does too much is in `known` of `tests/perf/suite-baseline.json`; a fix that saves work takes its line
  out there and writes a new baseline (`--update-baseline`).
- The developer may be working inside ri3. `./update` builds a release, replaces the programs in `dist/` and makes the
  running ri3 switch to them without closing any app. Do that after every fix that is on `main` and passed the checks,
  without asking (the developer wants fixes live at once), but only from the main checkout and only with such code.
- `./health` looks at the ri3 running on this desktop for ten seconds (CPU, wakeups, memory, how long layout changes take,
  new warnings in its log) and changes nothing. A scheduled agent runs it every hour and reports here what is new. Run it
  after an `./update` too. The goal: no action slower than on i3 (every operation of `tests/perf/latency.py`, first change and finished
  picture, and from a key press to the monitor), and no more resources than i3 needs. i3 is the floor, not the target: it
  has waste of its own. Each action should cost what it has to (a cursor move: a new cursor position; idle: no wakeups),
  so ri3 is better than i3 where i3 does more than needed.
- Fields added to what ri3 saves for its successor (`Con` in `ri3-tree`, `Saved` in `restart.rs`) need a default: the
  old version wrote the file the new one reads.
- Never point a test or a nested ri3 at the host's real session (its Wayland socket or `:0`) except through
  `RI3_NESTED=1`, which only opens a window.
- `docs/for-agents.md` is what AI agents on a ri3 desktop read (ri3 carries it along). It has to stand on its own, without
  links into this repository. Keep it true when commands, tools or paths change.

## The developer's machine
- You are not alone on it: the developer works on it and other agents test on it at the same time. Never put artificial
  load on it: no busy loops (`while true`, `while :; do :; done`), `yes`, `stress`/`stress-ng`, parallel builds or
  anything else run only to keep cores, memory or disks busy, also not inside a container or the VM (they share the
  host's cores). A race that
  shows only under load is reproduced deterministically (a delay in a test client, a forced ordering) or by running
  the test many times as it is.

## Disk hygiene (this is the developer's personal machine)
- Clean up when something actually grows, without micromanaging: `./dev cargo clean` once `target/` passes ~15 GB.
- After rebuilding the `ri3-dev` image, remove the previous image by its ID (`docker image rm <old id>`).
  Never run global prunes (`docker system/image/builder prune`): other projects' images and cache live there.
- Scratch files go in a directory of your own under `/tmp/claude-1000/ri3/` (e.g. `/tmp/claude-1000/ri3/<branch>`); delete
  that one when done, never the shared parent: other agents work in there at the same time. Screenshots and logs from e2e runs go in
  `target/e2e/` so `cargo clean` removes them too.

## Keeping compile times low
- Only the `ri3` crate depends on smithay. Logic that can be tested without a display (config, commands,
  layout tree, IPC types) lives in the light crates and is unit tested there.
- Do not add a dependency to a light crate without a strong reason; prefer the standard library.
- Dependencies are built with `opt-level = 2` in dev (see the root Cargo.toml), our crates with 0.
- Linking uses mold (set in the dev image).

## Compatibility references
- `./i3` is i3 4.25.1. `crates/ri3-config/specs/*.spec` are copied from `i3/parser-specs` and drive the parser
  at runtime, so syntax matches i3 exactly. Expected parser output in tests is ported from
  `i3/testcases/t/201-config-parser.t` and `t/187-commands-parser.t`.
- `./refs/smithay` is the smithay ri3 builds on: the commit in `crates/ri3/Cargo.toml`, from the branch `ri3` of the fork
  (remote `fork`; [docs/smithay.md](docs/smithay.md)). `refs/smithay/anvil` is its reference compositor.
