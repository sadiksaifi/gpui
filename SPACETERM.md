# SpaceTerm fork

SpaceTerm uses this fork of [zed-industries/gpui](https://github.com/zed-industries/gpui) as a Cargo git dependency pinned to a commit on `spaceterm`, the default branch. SpaceTerm's `mise run gpui:bump` pins a commit and adds a `pins/<sha>` tag to it, so a rebase never orphans a commit SpaceTerm has pinned. Never move or delete a `pins/` tag.

## Patches

The patches are the commits on `spaceterm` after upstream: `git log --reverse upstream/main..spaceterm`.

They began in the Zed fork, [sadiksaifi/zed](https://github.com/sadiksaifi/zed) at tag `spaceterm-2026-12-09`. Tag `spaceterm-zed-replay` holds those patches replayed onto `0881e969`, the upstream commit whose GPUI crates are identical to that fork's base. Each ported commit names its replayed commit in its `cherry picked from commit` line.

## AccessKit

The root `[patch.crates-io]` replaces the AccessKit packages with a commit of [sadiksaifi/accesskit](https://github.com/sadiksaifi/accesskit). That commit's package versions must equal the versions this workspace resolves. SpaceTerm's `mise run gpui:bump` copies this pin, so SpaceTerm always patches the same AccessKit commit as this fork.

## Monthly rebase

1. Fetch upstream with `git fetch upstream` and rebase `spaceterm` with `git rebase upstream/main`.
2. Run the validation below.
3. Push the rebased branch with `git push --force-with-lease origin spaceterm`.
4. In SpaceTerm, run `mise run gpui:bump`, then `mise run validate` and the native tests on macOS and Linux. The task pins this branch's head and the AccessKit commit it patches, and updates the fork packages in `Cargo.lock` and the Rust toolchain channel to match this fork.

## Validation

macOS:

```sh
cargo test -p gpui --lib --features test-support
cargo test -p gpui_platform_apple --features font-kit
cargo test -p gpui_platform_macos --features font-kit,test-support
cargo test -p gpui_renderer_wgpu
cargo test -p gpui_platform
```

Each `macos_*` example in `crates/gpui_platform/examples` is a native fixture that prints `status=pass`. Run each with `cargo run -p gpui_platform --example <name> --features native-test-support,font-kit`. `macos_titlebar_double_click` needs the title bar double-click action set to Fill.

Linux, with the Wayland and X11 development libraries installed:

```sh
cargo clippy -p gpui_platform_linux --tests --features wayland,x11 -- -D warnings
cargo clippy -p gpui_platform_linux --tests --features wayland -- -D warnings
cargo clippy -p gpui_platform_linux --tests --features x11 -- -D warnings
cargo test -p gpui --lib --features test-support
cargo test -p gpui_platform_linux --features test-support
xvfb-run -a sh -c 'GPUI_TEST_X11_DISPLAY=$DISPLAY cargo test -p gpui_platform_linux --features test-support -- --ignored'
cargo test -p gpui_renderer_wgpu -- --test-threads=1
cargo check -p gpui_platform_web --target wasm32-unknown-unknown
```

The headless renderer tests share one GPU device and hang when run in parallel on some drivers, so they run on one thread.

Windows cross check, which needs `llvm-rc` from LLVM 21 for the `gpui` build script:

```sh
cargo check --target x86_64-pc-windows-msvc -p gpui_platform_windows
```
