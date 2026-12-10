//! Where the hidden main window is created, decided purely from the saved
//! `WindowPlacement` and a few desktop facts so the rules are unit-testable.
//!
//! The saved restore rect (`normal_rect_px`, raw `rcNormalPosition` in
//! workspace coordinates) stays authoritative and round-trips verbatim through
//! SetWindowPlacement at reveal, exactly as under the winit host. The window
//! is created at that rect (shifted into screen space only to create it) so it
//! is born on the right monitor at the right DPI, and the first frame is
//! painted at the size it will be shown at.

use crate::core::state::WindowPlacement;

/// Physical bounding box of every monitor (the virtual screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScreenRect {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) width: i32,
    pub(super) height: i32,
}

/// The desktop facts the plan depends on, gathered from Win32 by the caller.
pub(super) struct Desktop<'a> {
    /// The primary work-area origin: the workspace -> screen offset.
    pub(super) work_area_origin: Option<[i32; 2]>,
    pub(super) virtual_screen: Option<ScreenRect>,
    /// Whether a screen-space rect intersects a connected monitor.
    pub(super) rect_on_monitor: &'a dyn Fn([i32; 4]) -> bool,
}

/// How the hidden window is first sized and positioned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum CreateGeometry {
    /// The outer rect in screen coordinates (the saved restore rect).
    OuterRect([i32; 4]),
    /// An outer top-left in physical pixels; the client is the logical size
    /// at the DPI of the monitor there.
    PhysicalPosition {
        position: [i32; 2],
        inner_logical: [f32; 2],
    },
    /// A legacy logical top-left (state from an older build); it becomes
    /// physical at the DPI of the monitor it probes to.
    LogicalPosition {
        position: [f32; 2],
        inner_logical: [f32; 2],
    },
    /// Windows picks the position; the client is the logical size.
    OsDefault { inner_logical: [f32; 2] },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct StartupPlan {
    pub(super) geometry: CreateGeometry,
    /// Create maximized (still hidden) so the first frame has the final size.
    pub(super) maximized: bool,
    /// The restore rect planted verbatim by SetWindowPlacement at reveal;
    /// `None` falls back to a plain first show (the winit host's
    /// `RevealPlan::Fallback`).
    pub(super) restore_rect: Option<[i32; 4]>,
}

pub(super) fn plan_startup(
    placement: &WindowPlacement,
    default_inner: [f32; 2],
    min_inner: [f32; 2],
    desktop: &Desktop<'_>,
) -> StartupPlan {
    if let Some((restore, screen)) = usable_restore_rect(placement, desktop) {
        return StartupPlan {
            geometry: CreateGeometry::OuterRect(screen),
            maximized: placement.maximized,
            restore_rect: Some(restore),
        };
    }
    let inner_logical = valid_window_size(placement, min_inner).unwrap_or(default_inner);
    let on_screen = |position: [i32; 2]| {
        desktop
            .virtual_screen
            .is_some_and(|screen| position_probe_on_virtual_screen(position, screen))
    };
    let geometry = if let Some(position) = placement.outer_position_px.filter(|p| on_screen(*p)) {
        CreateGeometry::PhysicalPosition {
            position,
            inner_logical,
        }
    } else if let Some(position) =
        valid_logical_position(placement).filter(|&[x, y]| on_screen([x as i32, y as i32]))
    {
        CreateGeometry::LogicalPosition {
            position,
            inner_logical,
        }
    } else {
        CreateGeometry::OsDefault { inner_logical }
    };
    StartupPlan {
        geometry,
        maximized: placement.maximized,
        restore_rect: None,
    }
}

/// The saved restore rect and its screen-space twin, when it is well formed
/// and still lands on a connected monitor (the winit host's `plan_reveal`).
fn usable_restore_rect(
    placement: &WindowPlacement,
    desktop: &Desktop<'_>,
) -> Option<([i32; 4], [i32; 4])> {
    let rect = placement.normal_rect_px?;
    if rect[2] <= rect[0] || rect[3] <= rect[1] {
        return None;
    }
    let [ox, oy] = desktop.work_area_origin?;
    let screen = [rect[0] + ox, rect[1] + oy, rect[2] + ox, rect[3] + oy];
    (desktop.rect_on_monitor)(screen).then_some((rect, screen))
}

fn valid_window_size(placement: &WindowPlacement, min_inner: [f32; 2]) -> Option<[f32; 2]> {
    let [width, height] = placement.inner_size?;
    (width.is_finite() && height.is_finite() && width >= min_inner[0] && height >= min_inner[1])
        .then_some([width, height])
}

fn valid_logical_position(placement: &WindowPlacement) -> Option<[f32; 2]> {
    let [x, y] = placement.outer_position?;
    (x.is_finite() && y.is_finite()).then_some([x, y])
}

/// A spot just inside the title bar (32 px right, 16 px down) must lie on the
/// virtual screen; right and bottom edges are exclusive.
pub(super) fn position_probe_on_virtual_screen(position: [i32; 2], screen: ScreenRect) -> bool {
    let probe_x = position[0] + 32;
    let probe_y = position[1] + 16;
    probe_x >= screen.left
        && probe_y >= screen.top
        && probe_x < screen.left + screen.width
        && probe_y < screen.top + screen.height
}

/// Logical client size to physical pixels at a DPI scale, rounded like
/// winit's `LogicalSize::to_physical`.
pub(super) fn physical_inner_size(inner_logical: [f32; 2], scale: f32) -> [i32; 2] {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    [
        (inner_logical[0] * scale).round().max(1.0) as i32,
        (inner_logical[1] * scale).round().max(1.0) as i32,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: ScreenRect = ScreenRect {
        left: -1152,
        top: 0,
        width: 1152 + 2560,
        height: 1440,
    };

    fn desktop<'a>(on_monitor: &'a dyn Fn([i32; 4]) -> bool) -> Desktop<'a> {
        Desktop {
            work_area_origin: Some([0, 0]),
            virtual_screen: Some(SCREEN),
            rect_on_monitor: on_monitor,
        }
    }

    fn placement() -> WindowPlacement {
        WindowPlacement {
            inner_size: Some([1280.0, 820.0]),
            outer_position: Some([100.0, 80.0]),
            outer_position_px: Some([150, 120]),
            normal_rect_px: Some([150, 120, 1750, 1180]),
            maximized: false,
        }
    }

    #[test]
    fn saved_restore_rect_on_a_monitor_creates_the_window_there() {
        let anywhere = |_: [i32; 4]| true;
        let plan = plan_startup(
            &placement(),
            [1280.0, 820.0],
            [860.0, 560.0],
            &desktop(&anywhere),
        );
        assert_eq!(
            plan.geometry,
            CreateGeometry::OuterRect([150, 120, 1750, 1180])
        );
        assert_eq!(plan.restore_rect, Some([150, 120, 1750, 1180]));
        assert!(!plan.maximized);
    }

    #[test]
    fn restore_rect_is_planted_verbatim_but_probed_in_screen_space() {
        // Top-docked taskbar: workspace (0,0) is screen (0,48).
        let seen = std::cell::Cell::new(None);
        let probe = |rect: [i32; 4]| {
            seen.set(Some(rect));
            true
        };
        let desktop = Desktop {
            work_area_origin: Some([0, 48]),
            virtual_screen: Some(SCREEN),
            rect_on_monitor: &probe,
        };
        let plan = plan_startup(&placement(), [1280.0, 820.0], [860.0, 560.0], &desktop);
        assert_eq!(seen.get(), Some([150, 168, 1750, 1228]));
        assert_eq!(
            plan.geometry,
            CreateGeometry::OuterRect([150, 168, 1750, 1228])
        );
        assert_eq!(plan.restore_rect, Some([150, 120, 1750, 1180]));
    }

    #[test]
    fn maximized_launch_keeps_the_restore_rect_and_creates_maximized() {
        let anywhere = |_: [i32; 4]| true;
        let saved = WindowPlacement {
            maximized: true,
            ..placement()
        };
        let plan = plan_startup(&saved, [1280.0, 820.0], [860.0, 560.0], &desktop(&anywhere));
        assert!(plan.maximized);
        assert_eq!(plan.restore_rect, Some([150, 120, 1750, 1180]));
    }

    #[test]
    fn disconnected_monitor_falls_back_to_the_position_hint() {
        let nowhere = |_: [i32; 4]| false;
        let plan = plan_startup(
            &placement(),
            [1280.0, 820.0],
            [860.0, 560.0],
            &desktop(&nowhere),
        );
        assert_eq!(
            plan.geometry,
            CreateGeometry::PhysicalPosition {
                position: [150, 120],
                inner_logical: [1280.0, 820.0],
            }
        );
        assert_eq!(plan.restore_rect, None);
    }

    #[test]
    fn off_screen_hints_fall_back_to_the_os_default_at_the_saved_size() {
        let nowhere = |_: [i32; 4]| false;
        let saved = WindowPlacement {
            outer_position_px: Some([-4000, 120]),
            // Legacy drift garbage from the field: far left of the desktop.
            outer_position: Some([-2321.0, 953.0]),
            ..placement()
        };
        let plan = plan_startup(&saved, [1280.0, 820.0], [860.0, 560.0], &desktop(&nowhere));
        assert_eq!(
            plan.geometry,
            CreateGeometry::OsDefault {
                inner_logical: [1280.0, 820.0]
            }
        );
    }

    #[test]
    fn legacy_logical_position_is_used_when_physical_is_missing() {
        let nowhere = |_: [i32; 4]| false;
        let saved = WindowPlacement {
            outer_position_px: None,
            normal_rect_px: None,
            ..placement()
        };
        let plan = plan_startup(&saved, [1280.0, 820.0], [860.0, 560.0], &desktop(&nowhere));
        assert_eq!(
            plan.geometry,
            CreateGeometry::LogicalPosition {
                position: [100.0, 80.0],
                inner_logical: [1280.0, 820.0],
            }
        );
    }

    #[test]
    fn undersized_or_degenerate_saved_geometry_is_ignored() {
        let anywhere = |_: [i32; 4]| true;
        let saved = WindowPlacement {
            inner_size: Some([200.0, 100.0]),
            normal_rect_px: Some([10, 10, 10, 500]),
            outer_position_px: None,
            outer_position: None,
            maximized: false,
        };
        let plan = plan_startup(&saved, [1280.0, 820.0], [860.0, 560.0], &desktop(&anywhere));
        assert_eq!(
            plan.geometry,
            CreateGeometry::OsDefault {
                inner_logical: [1280.0, 820.0]
            }
        );
        assert_eq!(plan.restore_rect, None);
    }

    #[test]
    fn first_run_uses_the_default_size() {
        let anywhere = |_: [i32; 4]| true;
        let plan = plan_startup(
            &WindowPlacement::default(),
            [1280.0, 820.0],
            [860.0, 560.0],
            &desktop(&anywhere),
        );
        assert_eq!(
            plan.geometry,
            CreateGeometry::OsDefault {
                inner_logical: [1280.0, 820.0]
            }
        );
        assert!(!plan.maximized);
    }

    #[test]
    fn probe_edges_match_the_winit_host() {
        let screen = ScreenRect {
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
        };
        assert!(position_probe_on_virtual_screen([100, 120], screen));
        assert!(position_probe_on_virtual_screen([-32, -16], screen));
        assert!(!position_probe_on_virtual_screen([-64, 120], screen));
        assert!(!position_probe_on_virtual_screen([1888, 120], screen));
        assert!(!position_probe_on_virtual_screen([100, 1080], screen));
    }

    #[test]
    fn logical_size_scales_to_physical_pixels() {
        assert_eq!(physical_inner_size([1280.0, 820.0], 1.25), [1600, 1025]);
        assert_eq!(physical_inner_size([1280.0, 820.0], 1.5), [1920, 1230]);
        assert_eq!(physical_inner_size([1280.0, 820.0], f32::NAN), [1280, 820]);
    }
}
