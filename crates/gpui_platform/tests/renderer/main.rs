//! Runs the shared rendering tests with [`gpui_platform::current_headless_renderer`]: Metal on
//! macOS. `gpui_renderer_wgpu` runs them with its own renderer.

mod shared;

use anyhow::{Context as _, Result};
use gpui::PlatformHeadlessRenderer;

fn headless_renderer() -> Result<Box<dyn PlatformHeadlessRenderer>> {
    gpui_platform::current_headless_renderer()?.context("this platform has no headless renderer")
}
