# Working on ri3

Read README.md first: it holds the product decisions and the crate layout.

## Workflow
- Single developer, no PRs: commit small, tested steps straight to `main` and push.
- Build, test and run only inside the dev container: `./dev cargo build`, `./dev cargo test`.
  Never install packages on the host; add them to `docker/dev/Dockerfile` instead.
- Never point a test or a nested ri3 at the host's real session (its Wayland socket or `:0`) except through
  `RI3_NESTED=1`, which only opens a window.

## Disk hygiene (this is the developer's personal machine)
- Clean up when something actually grows, without micromanaging: `./dev cargo clean` once `target/` passes ~15 GB.
- After rebuilding the `ri3-dev` image, remove the previous image by its ID (`docker image rm <old id>`).
  Never run global prunes (`docker system/image/builder prune`): other projects' images and cache live there.
- Scratch files go in `/tmp/claude-1000/ri3`; delete them when done. Screenshots and logs from e2e runs go in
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
- `./refs/smithay` is smithay v0.7.1; `refs/smithay/anvil` is its reference compositor.
