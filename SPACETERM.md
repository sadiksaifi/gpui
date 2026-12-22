# SpaceTerm fork

SpaceTerm uses this fork of [zed-industries/gpui](https://github.com/zed-industries/gpui) as a Cargo git dependency pinned to a commit on `spaceterm`, the default branch. SpaceTerm's `mise run gpui:bump` pins a commit and adds a `pins/<sha>` tag to it, so a rebase never orphans a commit SpaceTerm has pinned. Never move or delete a `pins/` tag.

## Patches

The patches are the commits on `spaceterm` after upstream: `git log --reverse upstream/main..spaceterm`.

One patch narrows the workspace to the platforms this fork carries: macOS, iOS and the web. It removes the Linux and Windows backends and renderer, and the public API, CI, docs and examples that only they used. `gpui_renderer_wgpu` draws for the web, and its native build exists for its tests.

They began in the Zed fork, [sadiksaifi/zed](https://github.com/sadiksaifi/zed) at tag `spaceterm-2026-12-09`. Tag `spaceterm-zed-replay` holds those patches replayed onto `0881e969`, the upstream commit whose GPUI crates are identical to that fork's base. Each ported commit names its replayed commit in its `cherry picked from commit` line.

## AccessKit

The root `[patch.crates-io]` replaces three AccessKit packages (`accesskit`, `accesskit_consumer` and `accesskit_macos`) with a commit of [sadiksaifi/accesskit](https://github.com/sadiksaifi/accesskit). That commit's package versions must equal the versions this workspace resolves. The browser gallery (`crates/gpui_platform_web/examples/hello_web`) and the website demo (`website/demos/counter`) are their own workspaces resolved from the root `Cargo.lock`, so they repeat this patch. Change all three manifests together. SpaceTerm's `mise run gpui:bump` copies this pin, so SpaceTerm always patches the same AccessKit commit as this fork.

## Monthly rebase

1. Fetch upstream with `git fetch upstream` and rebase `spaceterm` with `git rebase upstream/main`. When the rebase conflicts on a Linux or Windows file this fork removed, delete the file again with `git rm`. Then delete any new file, crate, feature, dependency, CI job or `cfg` branch that upstream added only for those platforms. Once, at the next rebase, also drop the older fork commits that touch only the removed platform code.
2. Run the validation below.
3. Push the rebased branch with `git push --force-with-lease origin spaceterm`.
4. In SpaceTerm, run `mise run gpui:bump`, then `mise run validate` and the native tests on macOS. The task pins this branch's head and the AccessKit commit it patches, and updates the fork packages in `Cargo.lock` and the Rust toolchain channel to match this fork.

## Validation

```sh
cargo test -p gpui --lib --features test-support
cargo test -p gpui_platform_apple --features font-kit
cargo test -p gpui_platform_macos --features font-kit,test-support
cargo test -p gpui_renderer_wgpu -- --test-threads=1
cargo test -p gpui_platform
cargo clippy --workspace --all-targets -- -D warnings
cargo check -p gpui_platform_ios --target aarch64-apple-ios-sim
cargo check -p gpui_platform_web --no-default-features --target wasm32-unknown-unknown
```

The headless renderer tests share one GPU device and hang when run in parallel on some drivers, so they run on one thread.

Each `macos_*` example in `crates/gpui_platform/examples` is a native fixture that prints `status=pass`. Run each with `cargo run -p gpui_platform --example <name> --features native-test-support,font-kit`. `macos_titlebar_double_click` needs the title bar double-click action set to Fill.
