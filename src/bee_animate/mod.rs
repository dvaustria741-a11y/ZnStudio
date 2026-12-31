//! **Clip Editor Plus** — Built directly on Rustudio's stock `AnimationClipEditor`
//! (`AnimationEditorPlugin`), enhanced with mobile UI fixes and Eclipse-style
//! animation tools while running side-by-side next to Clip Editor.

mod camera_path;
mod mobile_tools;
pub mod extras;
pub mod host;
pub mod ops;
pub mod rig_setup;
pub mod ui;

#[cfg(test)]
mod tests;

pub use host::{BeeAnimatePlugin, CAPABILITY, PLUGIN_ID};
pub use ui::CollapseMode;

mod preview;
pub mod project;
mod rig_ui;
mod timeline;
pub(crate) mod live;
#[cfg(not(target_arch = "wasm32"))]
mod recovery;
