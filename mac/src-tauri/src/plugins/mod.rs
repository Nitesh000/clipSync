//! Built-in plugins. Each is behind a Cargo feature so a lite build can
//! leave it out entirely.

#[cfg(feature = "clipboard")]
pub mod clipboard;
#[cfg(feature = "files")]
pub mod fastlane;
#[cfg(feature = "files")]
pub mod files;

use std::sync::Arc;

use crate::plugin::Plugin;

/// The built-ins compiled into this binary.
#[allow(clippy::vec_init_then_push)] // the pushes are cfg-gated
pub fn builtins() -> Vec<Arc<dyn Plugin>> {
    #[allow(unused_mut)]
    let mut v: Vec<Arc<dyn Plugin>> = Vec::new();
    #[cfg(feature = "clipboard")]
    v.push(Arc::new(clipboard::ClipboardPlugin::macos()));
    #[cfg(feature = "files")]
    v.push(Arc::new(files::FilesPlugin::new()));
    #[cfg(feature = "files")]
    v.push(Arc::new(fastlane::FastlanePlugin::macos()));
    v
}
