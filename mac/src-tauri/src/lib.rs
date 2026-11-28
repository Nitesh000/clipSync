//! ClipSync. `core`, `plugin`, `plugins` and `api` have no Tauri dependency
//! (they build and test with `--no-default-features`); `app` is the shell.

pub mod api;
pub mod core;
pub mod plugin;
pub mod plugins;

#[cfg(feature = "app")]
pub mod app;
