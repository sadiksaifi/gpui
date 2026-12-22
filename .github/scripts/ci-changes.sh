#!/usr/bin/env bash
# Decide which CI jobs a change needs.
#
# Reads NUL-separated changed paths on stdin and prints `job=true|false` lines
# for run_tests.yml. Pass `--all` to request every job without reading paths.
#
# A path that no rule recognizes requests every job, so new files and
# directories are checked in full until they are classified here.
set -euo pipefail

native=false    # tests, Clippy, doctests and API docs on macOS
miri=false      # Miri on the scheduler
deps=false      # cargo-shear, license checks and dependency review
scripts=false   # script and workflow linters (ShellCheck, actionlint, zizmor)
web=false       # Wasm checks and browser tests

# The crates whose tests the native jobs run, as their directories under
# `crates/`, along with the crates that depend on them. A change outside crate
# sources tests the whole workspace.
test_crates=()
test_workspace=false

all() {
    native=true miri=true deps=true scripts=true web=true test_workspace=true
}

classify() {
    local path="$1"

    case "$path" in
        website/*) ;;
        Cargo.toml | Cargo.lock | */Cargo.toml | */Cargo.lock) deps=true ;;
        LICENSE-* | */LICENSE-* | script/licenses/* | script/check-licenses) deps=true ;;
    esac

    case "$path" in
        .github/* | script/* | *.sh) scripts=true ;;
    esac

    case "$path" in
        # The site and docs have their own workflows.
        docs/* | website/*) ;;
        .github/workflows/check_docs.yml | .github/workflows/deploy_docs.yml) ;;

        crates/gpui_scheduler/*) miri=true native=true web=true ;;

        # Manifests and build scripts are resolved and compiled on every
        # host, even for a crate whose source is gated to one platform.
        crates/*/Cargo.toml | crates/*/build.rs) native=true web=true test_workspace=true ;;

        # These backends are gated at the crate root, so the web never
        # compiles their source.
        crates/gpui_platform_macos/* | crates/gpui_platform_apple/*) native=true ;;

        # The iOS simulator smoke runs in daily.yml instead of on pull requests.
        crates/gpui_platform_ios/* | .github/workflows/daily.yml | .github/scripts/ios-simulator-smoke.sh) ;;

        # The visual tests run in visual.yml instead of on pull requests, but
        # Clippy still checks the crate.
        crates/gpui_visual_tests/*) native=true ;;
        .github/workflows/visual.yml | .github/scripts/visual-baseline.sh) ;;

        # Integration tests, benches and examples only build natively, apart
        # from the web backend's.
        crates/gpui_platform_web/*) native=true web=true ;;
        crates/*/examples/* | crates/*/tests/* | crates/*/benches/*) native=true ;;

        # Every other crate is shared by all platforms.
        crates/*) native=true web=true ;;

        # Agent instructions and skills are not built or tested.
        .agents/* | .claude/*) ;;

        # Only `style` reads these, and it always runs.
        rustfmt.toml | .config/typos.toml | .gitignore | script/check-todos) ;;
        clippy.toml) native=true test_workspace=true ;;

        # Scripts that CI runs request the jobs that run them. Any other
        # script only needs the script linters, requested above.
        script/setup-sccache) all ;;
        script/sync-lockfile | .github/scripts/web-browser-smoke.sh) web=true ;;
        .github/actionlint.yaml | script/*) ;;

        # Markdown outside the crates is prose. Markdown inside a crate can be
        # included in rustdoc, so it is matched as crate source above.
        *.md) ;;

        *) all ;;
    esac

    case "$path" in
        crates/*/Cargo.toml | crates/*/build.rs | crates/gpui_visual_tests/*) ;;
        crates/*/*)
            path="${path#crates/}"
            test_crates+=("${path%%/*}")
            ;;
    esac
}

if [[ "${1:-}" == --all ]]; then
    all
else
    while IFS= read -r -d '' path; do
        classify "$path"
    done
fi

test_scope=
if [[ "$test_workspace" == false ]]; then
    test_scope=$(printf '%s\n' "${test_crates[@]}" | sort -u | paste -sd ' ' -)
fi

for job in native miri deps scripts web; do
    echo "$job=${!job}"
done
echo "test_crates=$test_scope"
