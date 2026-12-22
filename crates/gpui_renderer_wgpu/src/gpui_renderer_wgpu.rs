mod cosmic_text_system;
#[cfg(any(test, target_family = "wasm"))]
mod wgpu_atlas;
#[cfg(any(test, target_family = "wasm"))]
mod wgpu_backdrop;
#[cfg(any(test, target_family = "wasm"))]
mod wgpu_context;
#[cfg(any(test, target_family = "wasm"))]
mod wgpu_renderer;

pub use cosmic_text_system::*;
#[cfg(target_family = "wasm")]
pub use wgpu;
#[cfg(target_family = "wasm")]
pub use wgpu_renderer::{WgpuRenderer, WgpuSurfaceConfig};
#[cfg(any(test, target_family = "wasm"))]
pub use {wgpu_atlas::*, wgpu_context::*};
