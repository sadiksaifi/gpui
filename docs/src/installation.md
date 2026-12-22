---
title: Installation
description: Set up Rust, add GPUI to your project, and run your first window.
---

# Installation

Install Rust and Xcode, then add GPUI to your project.

## Requirements {#requirements}

Install [rustup](https://rustup.rs/) if you don't have it, then update to the
latest stable Rust and make it your default:

```sh
rustup update stable
rustup default stable
```

## System dependencies {#system-dependencies}

[Install and select Xcode](./platforms/macos.md#system-dependencies) for the
Metal shader tools.

## Add the crates {#add-the-crates}

From your project folder, add both crates with text rendering enabled:

```sh
cargo add gpui gpui_platform --features gpui_platform/font-kit
```

Use `gpui_platform::application()` in a standalone app to select the native
backend for your OS. If you're writing a library that leaves app startup to the
caller, depend on `gpui` alone for the app, window, and UI APIs.

To use a local copy of GPUI instead, follow the
[source checkout instructions](./quick-start.md#from-source).

## `gpui_platform` features {#platform-features}

- `font-kit` draws text glyphs. Apps that show text need it.
- `inspector` enables GPUI's element inspector.
- `test-support` enables GPUI's testing APIs.

## Verify the installation {#verify-the-installation}

Use the [Quick Start example](./quick-start.md#write-main) in your project. Run
`cargo run` from your project folder and check that a window opens and displays
text.
