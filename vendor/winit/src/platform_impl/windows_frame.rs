// rustudio: pure Windows undecorated-window frame, style, and WM_NCCALCSIZE helpers.
// Kept free of windows-sys types so unit tests run on every host target.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameMargins {
    pub left: i32,
    pub right: i32,
    pub top: i32,
    pub bottom: i32,
}

impl FrameMargins {
    pub const ZERO: Self = Self { left: 0, right: 0, top: 0, bottom: 0 };
}

/// Strip native titlebar and window-edge border styles from undecorated windows.
///
/// Retaining `WS_CAPTION` on top-level undecorated windows causes Windows DWM and
/// graphics drivers (DXGI/Vulkan/WGL) to reserve or offset presentation surfaces by
/// the ~31-32px caption height while client mouse coordinates remain at y = 0.
/// `WS_SIZEBOX`, `WS_MAXIMIZEBOX`, `WS_MINIMIZEBOX`, and `WS_SYSMENU` stay intact
/// so Aero Snap, Windows 11 Snap Layouts, resizing, and system menus keep working.
pub(crate) fn strip_undecorated_styles(
    decorated: bool,
    mut style: u32,
    mut style_ex: u32,
    ws_caption: u32,
    ws_border: u32,
    ws_ex_windowedge: u32,
) -> (u32, u32) {
    if !decorated {
        style &= !(ws_caption | ws_border);
        style_ex &= !ws_ex_windowedge;
    }
    (style, style_ex)
}

/// Compute the client rectangle for an undecorated window in `WM_NCCALCSIZE`.
///
/// Applied identically for both `wParam == 0` (`*mut RECT`) and `wParam != 0`
/// (`&mut NCCALCSIZE_PARAMS::rgrc[0]`) so `CreateWindowExW`, DWM, and drivers
/// always agree with the live client rect.
///
/// Unlike winit's old `top += 1; bottom += 1;` shadow hack, restored windows keep
/// `rcClient == rcWindow` (zero insets, bottom never pushed outside the window);
/// native DWM drop shadows are provided via `DwmExtendFrameIntoClientArea`.
pub(crate) fn calc_undecorated_client_rect(
    proposed: FrameRect,
    is_maximized: bool,
    is_fullscreen: bool,
    monitor_work_area: Option<FrameRect>,
) -> FrameRect {
    if is_maximized && !is_fullscreen {
        if let Some(work_area) = monitor_work_area {
            return work_area;
        }
    }
    proposed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskbarEdge {
    Left,
    Top,
    Right,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MaxWindowInfo {
    pub pos_x: i32,
    pub pos_y: i32,
    pub width: i32,
    pub height: i32,
}

/// Compute `MINMAXINFO.ptMaxPosition` and `MINMAXINFO.ptMaxSize` for an
/// undecorated window (`WS_CAPTION` stripped) so Windows maximizes the outer
/// window frame to the monitor's work area rather than covering the taskbar.
///
/// When `work_area == monitor` and an auto-hide taskbar is active, shrinks the
/// matching screen edge by 1px so moving the pointer to that edge still summons
/// the taskbar.
pub(crate) fn calc_undecorated_max_info(
    monitor: FrameRect,
    work_area: FrameRect,
    auto_hide_edge: Option<TaskbarEdge>,
) -> MaxWindowInfo {
    let mut pos_x = work_area.left - monitor.left;
    let mut pos_y = work_area.top - monitor.top;
    let mut width = (work_area.right - work_area.left).max(0);
    let mut height = (work_area.bottom - work_area.top).max(0);

    if work_area == monitor {
        if let Some(edge) = auto_hide_edge {
            match edge {
                TaskbarEdge::Left => {
                    pos_x += 1;
                    width = (width - 1).max(0);
                }
                TaskbarEdge::Top => {
                    pos_y += 1;
                    height = (height - 1).max(0);
                }
                TaskbarEdge::Right => {
                    width = (width - 1).max(0);
                }
                TaskbarEdge::Bottom => {
                    height = (height - 1).max(0);
                }
            }
        }
    }

    MaxWindowInfo { pos_x, pos_y, width, height }
}

/// Return the desired `DwmExtendFrameIntoClientArea` margins for a window's flags.
///
/// Returns `None` for child or transparent windows (which manage DWM blur separately).
/// Uses a 1px bottom margin (`top: 0`) when restored so DWM renders its full 4-sided
/// drop shadow without painting a 1px top strip, and resets to `ZERO` while maximized
/// or fullscreen so DWM never paints a stray strip over the taskbar.
pub(crate) fn undecorated_dwm_shadow_margins(
    decorated: bool,
    undecorated_shadow: bool,
    transparent: bool,
    child: bool,
    fullscreen: bool,
    maximized: bool,
) -> Option<FrameMargins> {
    if child || transparent {
        return None;
    }
    if !decorated && undecorated_shadow && !fullscreen && !maximized {
        Some(FrameMargins { left: 0, right: 0, top: 0, bottom: 1 })
    } else {
        Some(FrameMargins::ZERO)
    }
}

/// Whether to request Windows 11 rounded corners (`DWMWCP_ROUND`) explicitly.
///
/// Windows 11 auto-rounds windows with `WS_CAPTION`; when `WS_CAPTION` is stripped
/// for custom chrome, requesting `DWMWCP_ROUND` restores native rounded corners
/// when restored and sharp corners when maximized or fullscreen (Windows 10 safely
/// ignores the unknown attribute).
pub(crate) fn undecorated_corner_round_override(
    decorated: bool,
    undecorated_shadow: bool,
    child: bool,
    fullscreen: bool,
    maximized: bool,
) -> Option<bool> {
    if child {
        return None;
    }
    Some(!decorated && undecorated_shadow && !fullscreen && !maximized)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WS_BORDER: u32 = 0x0080_0000;
    const WS_DLGFRAME: u32 = 0x0040_0000;
    const WS_CAPTION: u32 = WS_BORDER | WS_DLGFRAME;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_SIZEBOX: u32 = 0x0004_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
    const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
    const WS_EX_WINDOWEDGE: u32 = 0x0000_0100;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    const WS_EX_ACCEPTFILES: u32 = 0x0000_0010;

    #[test]
    fn undecorated_strips_caption_and_border_but_keeps_snap_styles() {
        let base_style = WS_CAPTION
            | WS_BORDER
            | WS_CLIPSIBLINGS
            | WS_SYSMENU
            | WS_SIZEBOX
            | WS_MAXIMIZEBOX
            | WS_MINIMIZEBOX;
        let base_ex = WS_EX_WINDOWEDGE | WS_EX_ACCEPTFILES | WS_EX_APPWINDOW;

        let (style, ex) = strip_undecorated_styles(
            false,
            base_style,
            base_ex,
            WS_CAPTION,
            WS_BORDER,
            WS_EX_WINDOWEDGE,
        );

        assert_eq!(style & WS_CAPTION, 0);
        assert_eq!(style & WS_BORDER, 0);
        assert_eq!(ex & WS_EX_WINDOWEDGE, 0);
        assert_ne!(style & WS_SIZEBOX, 0);
        assert_ne!(style & WS_MAXIMIZEBOX, 0);
        assert_ne!(style & WS_MINIMIZEBOX, 0);
        assert_ne!(style & WS_SYSMENU, 0);
        assert_ne!(style & WS_CLIPSIBLINGS, 0);
        assert_ne!(ex & WS_EX_APPWINDOW, 0);
        assert_ne!(ex & WS_EX_ACCEPTFILES, 0);
    }

    #[test]
    fn decorated_preserves_caption_and_window_edge() {
        let base_style = WS_CAPTION | WS_BORDER | WS_CLIPSIBLINGS | WS_SYSMENU | WS_SIZEBOX;
        let base_ex = WS_EX_WINDOWEDGE | WS_EX_ACCEPTFILES;

        let (style, ex) = strip_undecorated_styles(
            true,
            base_style,
            base_ex,
            WS_CAPTION,
            WS_BORDER,
            WS_EX_WINDOWEDGE,
        );

        assert_eq!(style, base_style);
        assert_eq!(ex, base_ex);
    }

    #[test]
    fn restored_undecorated_client_rect_has_zero_inset_and_no_bottom_overflow() {
        let proposed = FrameRect { left: 100, top: 80, right: 1380, bottom: 880 };
        let work_area = FrameRect { left: 0, top: 0, right: 1920, bottom: 1040 };

        let client = calc_undecorated_client_rect(proposed, false, false, Some(work_area));

        assert_eq!(client, proposed);
        assert_eq!(client.top, proposed.top);
        assert_eq!(client.bottom, proposed.bottom);
    }

    #[test]
    fn maximized_undecorated_clamps_border_overhang_to_work_area() {
        let proposed = FrameRect { left: -8, top: -8, right: 1928, bottom: 1048 };
        let work_area = FrameRect { left: 0, top: 0, right: 1920, bottom: 1040 };

        let client = calc_undecorated_client_rect(proposed, true, false, Some(work_area));

        assert_eq!(client, work_area);
    }

    #[test]
    fn fullscreen_ignores_maximized_work_area_clamping() {
        let monitor = FrameRect { left: 0, top: 0, right: 1920, bottom: 1080 };
        let work_area = FrameRect { left: 0, top: 0, right: 1920, bottom: 1040 };

        let client = calc_undecorated_client_rect(monitor, true, true, Some(work_area));

        assert_eq!(client, monitor);
    }

    #[test]
    fn fullscreen_bounds_do_not_retain_work_area() {
        let monitor = FrameRect { left: -1920, top: 0, right: 0, bottom: 1080 };
        let taskbar_area = FrameRect { left: -1920, top: 0, right: 0, bottom: 1040 };

        let client = calc_undecorated_client_rect(monitor, true, true, Some(taskbar_area));

        assert_eq!(client, monitor);
    }

    #[test]
    fn dwm_shadow_margins_use_bottom_only_and_reset_for_decorated_maximized_or_fullscreen() {
        assert_eq!(
            undecorated_dwm_shadow_margins(false, true, false, false, false, false),
            Some(FrameMargins { left: 0, right: 0, top: 0, bottom: 1 })
        );
        assert_eq!(
            undecorated_dwm_shadow_margins(false, true, false, false, false, true),
            Some(FrameMargins::ZERO)
        );
        assert_eq!(
            undecorated_dwm_shadow_margins(true, false, false, false, false, false),
            Some(FrameMargins::ZERO)
        );
        assert_eq!(
            undecorated_dwm_shadow_margins(false, true, false, false, true, false),
            Some(FrameMargins::ZERO)
        );
        assert_eq!(
            undecorated_dwm_shadow_margins(false, false, false, false, false, false),
            Some(FrameMargins::ZERO)
        );
        assert_eq!(undecorated_dwm_shadow_margins(false, true, true, false, false, false), None);
        assert_eq!(undecorated_dwm_shadow_margins(false, true, false, true, false, false), None);
    }

    #[test]
    fn corner_round_override_tracks_undecorated_shadow_and_maximized_state() {
        assert_eq!(
            undecorated_corner_round_override(false, true, false, false, false),
            Some(true)
        );
        assert_eq!(
            undecorated_corner_round_override(false, true, false, false, true),
            Some(false)
        );
        assert_eq!(
            undecorated_corner_round_override(true, false, false, false, false),
            Some(false)
        );
        assert_eq!(
            undecorated_corner_round_override(false, true, false, true, false),
            Some(false)
        );
        assert_eq!(
            undecorated_corner_round_override(false, false, false, false, false),
            Some(false)
        );
        assert_eq!(undecorated_corner_round_override(false, true, true, false, false), None);
    }

    #[test]
    fn undecorated_max_info_respects_taskbar_work_area_and_secondary_monitors() {
        // Primary 1920x1080 with 40px bottom taskbar -> max height 1040, never covers taskbar.
        let monitor = FrameRect { left: 0, top: 0, right: 1920, bottom: 1080 };
        let work = FrameRect { left: 0, top: 0, right: 1920, bottom: 1040 };
        assert_eq!(
            calc_undecorated_max_info(monitor, work, None),
            MaxWindowInfo { pos_x: 0, pos_y: 0, width: 1920, height: 1040 }
        );

        // Secondary monitor to the left with top taskbar (48px).
        let mon_left = FrameRect { left: -1920, top: 0, right: 0, bottom: 1080 };
        let work_left = FrameRect { left: -1920, top: 48, right: 0, bottom: 1080 };
        assert_eq!(
            calc_undecorated_max_info(mon_left, work_left, None),
            MaxWindowInfo { pos_x: 0, pos_y: 48, width: 1920, height: 1032 }
        );

        // Auto-hide bottom taskbar (work == monitor) leaves 1px edge strip.
        assert_eq!(
            calc_undecorated_max_info(monitor, monitor, Some(TaskbarEdge::Bottom)),
            MaxWindowInfo { pos_x: 0, pos_y: 0, width: 1920, height: 1079 }
        );
        assert_eq!(
            calc_undecorated_max_info(monitor, monitor, Some(TaskbarEdge::Left)),
            MaxWindowInfo { pos_x: 1, pos_y: 0, width: 1919, height: 1080 }
        );
    }
}
