/// Container for dockable tabs.
pub mod dock_area;

/// Trait for tab-viewing types.
pub mod tab_viewer;

pub use dock_area::{
    AllowedSplits, DockArea, SEPARATOR_DRAG_STATE_ID, SEPARATOR_HIT_RECTS_ID,
    is_dragging_separator, point_hits_separator, resize_split_preserving_siblings,
    separator_hit_rects,
};
pub use tab_viewer::TabViewer;
