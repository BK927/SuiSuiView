//! Where the hidden main window is created, decided purely from the saved
//! `WindowPlacement` and a few desktop facts so the rules are unit-testable.
//!
//! The saved restore rect (`normal_rect_px`, raw `rcNormalPosition` in
//! workspace coordinates) stays authoritative and round-trips verbatim through
//! SetWindowPlacement at reveal, exactly as under the winit host. The window
//! is created at that rect (shifted into screen space only to create it) so it
//! is born on the right monitor at the right DPI, and the first frame is
//! painted at the size it will be shown at.
//!
//! The restore rect is used only when it lands on a connected monitor AND
//! fits that monitor's work area (`window_fit`, shared with the winit host).
//! Otherwise, and on first run, the window is created fitted to the work area
//! and centered there, or maximized when even the minimum size does not fit.

use crate::app::window_fit::{self, FitDesktop, MonitorWorkArea};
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
    /// The primary monitor's work area: where a window with no usable saved
    /// restore rect is fitted and centered.
    pub(super) primary: Option<MonitorWorkArea>,
    /// The connected monitor a screen-space rect lands on, with its work
    /// area (`MonitorFromRect`, `None` when it is on no monitor).
    pub(super) monitor_for_rect: &'a dyn Fn([i32; 4]) -> Option<MonitorWorkArea>,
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
    let on_screen = |position: [i32; 2]| {
        desktop
            .virtual_screen
            .is_some_and(|screen| position_probe_on_virtual_screen(position, screen))
    };
    let physical_hint = placement.outer_position_px.filter(|p| on_screen(*p));
    let logical_hint =
        valid_logical_position(placement).filter(|&[x, y]| on_screen([x as i32, y as i32]));
    let fit = window_fit::plan_startup_fit(
        placement,
        physical_hint.is_some() || logical_hint.is_some(),
        default_inner,
        min_inner,
        &FitDesktop {
            work_area_origin: desktop.work_area_origin,
            primary: desktop.primary,
            monitor_for_rect: desktop.monitor_for_rect,
        },
    );
    if let Some((restore, screen)) = fit.restore_rect {
        return StartupPlan {
            geometry: CreateGeometry::OuterRect(screen),
            maximized: fit.maximized,
            restore_rect: Some(restore),
        };
    }
    let inner_logical = fit.inner_logical;
    let geometry = if let Some(position) = fit.centered_position.or(physical_hint) {
        CreateGeometry::PhysicalPosition {
            position,
            inner_logical,
        }
    } else if let Some(position) = logical_hint {
        CreateGeometry::LogicalPosition {
            position,
            inner_logical,
        }
    } else {
        CreateGeometry::OsDefault { inner_logical }
    };
    StartupPlan {
        geometry,
        maximized: fit.maximized,
        restore_rect: None,
    }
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
    /// The primary 2560x1440 monitor at 100 % (40 px taskbar).
    const PRIMARY: MonitorWorkArea = MonitorWorkArea {
        work: [0, 0, 2560, 1400],
        scale: 1.0,
        frame: [16, 39],
    };
    /// Issue #4's laptop: 1920x1080 at 150 % (work area 1920x1008).
    const LAPTOP: MonitorWorkArea = MonitorWorkArea {
        work: [0, 0, 1920, 1008],
        scale: 1.5,
        frame: [22, 56],
    };
    const DEFAULT: [f32; 2] = [1280.0, 820.0];
    const MIN: [f32; 2] = [860.0, 560.0];

    fn anywhere(_: [i32; 4]) -> Option<MonitorWorkArea> {
        Some(PRIMARY)
    }

    fn nowhere(_: [i32; 4]) -> Option<MonitorWorkArea> {
        None
    }

    fn desktop<'a>(
        monitor_for_rect: &'a dyn Fn([i32; 4]) -> Option<MonitorWorkArea>,
    ) -> Desktop<'a> {
        Desktop {
            work_area_origin: Some([0, 0]),
            virtual_screen: Some(SCREEN),
            primary: Some(PRIMARY),
            monitor_for_rect,
        }
    }

    fn laptop_desktop<'a>(
        monitor_for_rect: &'a dyn Fn([i32; 4]) -> Option<MonitorWorkArea>,
    ) -> Desktop<'a> {
        Desktop {
            work_area_origin: Some([0, 0]),
            virtual_screen: Some(ScreenRect {
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
            }),
            primary: Some(LAPTOP),
            monitor_for_rect,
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

    /// The 1280x820 default centered on `PRIMARY` (outer 1296x859).
    const CENTERED_ON_PRIMARY: [i32; 2] = [632, 270];

    #[test]
    fn saved_restore_rect_on_a_monitor_creates_the_window_there() {
        let plan = plan_startup(&placement(), DEFAULT, MIN, &desktop(&anywhere));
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
            Some(PRIMARY)
        };
        let desktop = Desktop {
            work_area_origin: Some([0, 48]),
            ..desktop(&probe)
        };
        let plan = plan_startup(&placement(), DEFAULT, MIN, &desktop);
        assert_eq!(seen.get(), Some([150, 168, 1750, 1228]));
        assert_eq!(
            plan.geometry,
            CreateGeometry::OuterRect([150, 168, 1750, 1228])
        );
        assert_eq!(plan.restore_rect, Some([150, 120, 1750, 1180]));
    }

    #[test]
    fn maximized_launch_keeps_the_restore_rect_and_creates_maximized() {
        let saved = WindowPlacement {
            maximized: true,
            ..placement()
        };
        let plan = plan_startup(&saved, DEFAULT, MIN, &desktop(&anywhere));
        assert!(plan.maximized);
        assert_eq!(plan.restore_rect, Some([150, 120, 1750, 1180]));
    }

    #[test]
    fn disconnected_monitor_refits_the_window_on_the_primary() {
        let plan = plan_startup(&placement(), DEFAULT, MIN, &desktop(&nowhere));
        assert_eq!(
            plan.geometry,
            CreateGeometry::PhysicalPosition {
                position: CENTERED_ON_PRIMARY,
                inner_logical: DEFAULT,
            }
        );
        assert_eq!(plan.restore_rect, None);
    }

    #[test]
    fn oversized_saved_rect_is_refitted_and_keeps_its_maximized_flag() {
        // The placement 1.2.2 and earlier saved on the issue's laptop:
        // 1942x1286 outer on a 1920x1008 work area.
        let laptop = |_: [i32; 4]| Some(LAPTOP);
        let saved = WindowPlacement {
            inner_size: Some(DEFAULT),
            outer_position: Some([51.0, 51.0]),
            outer_position_px: Some([76, 76]),
            normal_rect_px: Some([76, 76, 2018, 1362]),
            maximized: true,
        };
        let plan = plan_startup(&saved, DEFAULT, MIN, &laptop_desktop(&laptop));
        assert_eq!(
            plan.geometry,
            CreateGeometry::PhysicalPosition {
                position: [96, 50],
                inner_logical: [1137.0, 567.0],
            }
        );
        assert!(plan.maximized);
        assert_eq!(plan.restore_rect, None);
    }

    #[test]
    fn saved_rect_on_a_large_secondary_monitor_is_kept() {
        // Fits the external monitor's work area, not the laptop's.
        let external = MonitorWorkArea {
            work: [1920, 0, 5760, 2100],
            ..PRIMARY
        };
        let on_external = |_: [i32; 4]| Some(external);
        let saved = WindowPlacement {
            outer_position_px: Some([2000, 100]),
            normal_rect_px: Some([2000, 100, 4400, 1500]),
            ..placement()
        };
        let plan = plan_startup(&saved, DEFAULT, MIN, &laptop_desktop(&on_external));
        assert_eq!(
            plan.geometry,
            CreateGeometry::OuterRect([2000, 100, 4400, 1500])
        );
        assert_eq!(plan.restore_rect, Some([2000, 100, 4400, 1500]));
    }

    #[test]
    fn unknown_work_area_falls_back_to_the_os_default_at_the_saved_size() {
        let saved = WindowPlacement {
            outer_position_px: Some([-4000, 120]),
            // Legacy drift garbage from the field: far left of the desktop.
            outer_position: Some([-2321.0, 953.0]),
            ..placement()
        };
        let desktop = Desktop {
            primary: None,
            ..desktop(&nowhere)
        };
        let plan = plan_startup(&saved, DEFAULT, MIN, &desktop);
        assert_eq!(
            plan.geometry,
            CreateGeometry::OsDefault {
                inner_logical: [1280.0, 820.0]
            }
        );
    }

    #[test]
    fn legacy_logical_position_is_used_when_physical_is_missing() {
        let saved = WindowPlacement {
            outer_position_px: None,
            normal_rect_px: None,
            ..placement()
        };
        let plan = plan_startup(&saved, DEFAULT, MIN, &desktop(&nowhere));
        assert_eq!(
            plan.geometry,
            CreateGeometry::LogicalPosition {
                position: [100.0, 80.0],
                inner_logical: [1280.0, 820.0],
            }
        );
    }

    #[test]
    fn legacy_oversized_size_is_clamped_to_the_primary_work_area() {
        let saved = WindowPlacement {
            outer_position_px: Some([76, 76]),
            normal_rect_px: None,
            ..placement()
        };
        let plan = plan_startup(&saved, DEFAULT, MIN, &laptop_desktop(&nowhere));
        assert_eq!(
            plan.geometry,
            CreateGeometry::PhysicalPosition {
                position: [76, 76],
                inner_logical: [1137.0, 567.0],
            }
        );
        assert_eq!(plan.restore_rect, None);
    }

    #[test]
    fn undersized_or_degenerate_saved_geometry_is_ignored() {
        let saved = WindowPlacement {
            inner_size: Some([200.0, 100.0]),
            normal_rect_px: Some([10, 10, 10, 500]),
            outer_position_px: None,
            outer_position: None,
            maximized: false,
        };
        let plan = plan_startup(&saved, DEFAULT, MIN, &desktop(&anywhere));
        assert_eq!(
            plan.geometry,
            CreateGeometry::PhysicalPosition {
                position: CENTERED_ON_PRIMARY,
                inner_logical: DEFAULT,
            }
        );
        assert_eq!(plan.restore_rect, None);
    }

    #[test]
    fn first_run_keeps_the_default_size_centered_on_a_large_screen() {
        let plan = plan_startup(
            &WindowPlacement::default(),
            DEFAULT,
            MIN,
            &desktop(&anywhere),
        );
        assert_eq!(
            plan.geometry,
            CreateGeometry::PhysicalPosition {
                position: CENTERED_ON_PRIMARY,
                inner_logical: DEFAULT,
            }
        );
        assert!(!plan.maximized);
    }

    #[test]
    fn first_run_is_fitted_to_1080p_at_150_percent() {
        let plan = plan_startup(
            &WindowPlacement::default(),
            DEFAULT,
            MIN,
            &laptop_desktop(&nowhere),
        );
        assert_eq!(
            plan.geometry,
            CreateGeometry::PhysicalPosition {
                position: [96, 50],
                inner_logical: [1137.0, 567.0],
            }
        );
        assert!(!plan.maximized);
        // Outer rect = client at 150 % plus the frame, inside the work area.
        let [w, h] = physical_inner_size([1137.0, 567.0], 1.5);
        let outer = [96, 50, 96 + w + 22, 50 + h + 56];
        assert!(outer[2] <= 1920 && outer[3] <= 1008);
    }

    #[test]
    fn first_run_on_a_screen_too_small_for_the_minimum_creates_maximized() {
        // 1366x768 at 125 %: 560 logical + title bar overflows 728 px.
        let small = MonitorWorkArea {
            work: [0, 0, 1366, 728],
            scale: 1.25,
            frame: [20, 49],
        };
        let desktop = Desktop {
            primary: Some(small),
            ..laptop_desktop(&nowhere)
        };
        let plan = plan_startup(&WindowPlacement::default(), DEFAULT, MIN, &desktop);
        assert!(plan.maximized);
        assert_eq!(plan.restore_rect, None);
        let CreateGeometry::PhysicalPosition { inner_logical, .. } = plan.geometry else {
            panic!("expected a fitted geometry, got {:?}", plan.geometry);
        };
        assert!(inner_logical[0] >= MIN[0] && inner_logical[1] >= MIN[1]);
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
