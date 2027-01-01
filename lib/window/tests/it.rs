//! Every integration test of stencil-window, linked into one binary: one link
//! of the crate and its dependencies instead of one per test file.

#[cfg(not(target_family = "wasm"))]
pub mod clipboard;
pub mod page;
#[cfg(feature = "system")]
pub mod system;
