//! Startup sizing against a monitor's work area, shared by the winit host and
//! the opt-in Win32 host (issue #4: the 1280x820 logical default is taller
//! than a 1920x1080 screen at 150 %, and that oversized placement was then
//! saved and reused on every launch).
//!
//! A window with no usable saved restore rect is fitted inside the work area
//! of the monitor it will appear on and centered there. A saved restore rect
//! is usable only when it lands on a connected monitor AND fits that
//! monitor's work area. The rect itself is never rewritten or translated:
//! placement stays a verbatim Get/SetWindowPlacement round-trip (every
//! coordinate translation added there bred a bug); this module only decides
//! usable or not. The math is pure so it is testable without Win32.

use crate::core::state::WindowPlacement;

/// The share of the work area a fitted window may cover (outer rect, frame
/// included), so a first-run window keeps clear of the taskbar and the edges.
const FIT_WORK_AREA_SHARE: f64 = 0.9;

/// A monitor's work area and what sizing a window on it needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct MonitorWorkArea {
    /// `rcWork` in physical screen pixels: `[left, top, right, bottom]`.
    pub(in crate::app) work: [i32; 4],
    /// The monitor's DPI scale (1.0 = 96 DPI).
    pub(in crate::app) scale: f64,
    /// Physical pixels the window frame adds to the client size,
    /// `[width, height]`: title bar and borders, including the invisible
    /// resize borders, as `AdjustWindowRectExForDpi` reports at this DPI.
    pub(in crate::app) frame: [i32; 2],
}

/// A window fitted to a work area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct FittedWindow {
    /// Client size in logical pixels; the restore size when `maximized`.
    pub(in crate::app) inner_logical: [f32; 2],
    /// Outer top-left in physical screen pixels, centered in the work area.
    pub(in crate::app) outer_position: [i32; 2],
    /// Even the minimum size does not fit the work area: start maximized.
    pub(in crate::app) maximized: bool,
}

/// Fit `preferred_inner` (logical) to `monitor`'s work area. Each side is
/// clamped so the outer rect covers at most `FIT_WORK_AREA_SHARE` of the work
/// area, but never below `min_inner`; a size that already fits is kept
/// exactly (1280x820 on a large screen). The window is centered.
///
/// Priority on a very small screen: when even `min_inner` plus the frame
/// overflows the whole work area (1366x768 at 125 % leaves about 566 logical
/// pixels of height for a 560 minimum plus a title bar), the minimum size wins
/// over fitting, so the restore size never drops below `min_inner`, and the
/// window starts maximized so what the user sees on launch still fits the
/// screen. A restore rect taller or wider than the work area is pinned to the
/// work area's top-left instead of centered past it, keeping its title bar
/// reachable after a restore.
pub(in crate::app) fn fit_to_work_area(
    monitor: &MonitorWorkArea,
    preferred_inner: [f32; 2],
    min_inner: [f32; 2],
) -> FittedWindow {
    let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    let [left, top, right, bottom] = monitor.work;
    let work = [(right - left).max(0), (bottom - top).max(0)];
    let fit_axis = |axis: usize| {
        let cap =
            (f64::from(work[axis]) * FIT_WORK_AREA_SHARE - f64::from(monitor.frame[axis])) / scale;
        let preferred = f64::from(preferred_inner[axis]);
        let fitted = if preferred <= cap {
            preferred
        } else {
            cap.floor()
        };
        fitted.max(f64::from(min_inner[axis]))
    };
    let inner = [fit_axis(0), fit_axis(1)];
    // Rounded like winit's `LogicalSize::to_physical` and the Win32 host's
    // `physical_inner_size`, so the outer rect is the one actually created.
    let outer = |axis: usize, logical: f64| (logical * scale).round() as i32 + monitor.frame[axis];
    let maximized = (0..2).any(|axis| outer(axis, f64::from(min_inner[axis])) > work[axis]);
    FittedWindow {
        inner_logical: [inner[0] as f32, inner[1] as f32],
        outer_position: [
            left + ((work[0] - outer(0, inner[0])) / 2).max(0),
            top + ((work[1] - outer(1, inner[1])) / 2).max(0),
        ],
        maximized,
    }
}

/// Whether a saved restore rect (outer, physical pixels) fits `monitor`'s work
/// area. Only the size is judged. The invisible resize borders may overhang
/// the work area (a window whose visible frame exactly fills it is that much
/// larger), so one frame width of slack is allowed on each axis.
pub(in crate::app) fn restore_rect_fits(rect: [i32; 4], monitor: &MonitorWorkArea) -> bool {
    let slack = monitor.frame[0].max(0);
    let [left, top, right, bottom] = monitor.work;
    rect[2] - rect[0] <= right - left + slack && rect[3] - rect[1] <= bottom - top + slack
}

/// What the saved restore rect is good for at startup.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) enum SavedRestoreRect {
    /// On a connected monitor and fits it: planted verbatim at reveal.
    /// `screen` is its screen-space twin (the probe rect).
    Usable { restore: [i32; 4], screen: [i32; 4] },
    /// Present but unusable: malformed, its monitor is gone
    /// (`monitor: None`), or larger than that monitor's work area.
    Unusable { monitor: Option<MonitorWorkArea> },
    /// None saved: first run, or state from a build that predates it.
    Absent,
}

/// The desktop facts the startup decision depends on, gathered from Win32 by
/// the caller (closures keep it testable).
pub(in crate::app) struct FitDesktop<'a> {
    /// The primary work-area origin: the workspace -> screen offset.
    pub(in crate::app) work_area_origin: Option<[i32; 2]>,
    /// The primary monitor: where the OS-default window appears, so a window
    /// with no usable saved rect is fitted and centered there.
    pub(in crate::app) primary: Option<MonitorWorkArea>,
    /// The connected monitor a screen-space rect lands on (`MonitorFromRect`
    /// with `MONITOR_DEFAULTTONULL`) and its work area; `None` when none.
    pub(in crate::app) monitor_for_rect: &'a dyn Fn([i32; 4]) -> Option<MonitorWorkArea>,
}

/// Judge the saved restore rect against the monitor it lands on, never the
/// primary work area: a window saved on a large external monitor keeps its
/// placement, and one saved too big for its own monitor does not.
pub(in crate::app) fn classify_restore_rect(
    normal_rect_px: Option<[i32; 4]>,
    desktop: &FitDesktop<'_>,
) -> SavedRestoreRect {
    let Some(rect) = normal_rect_px else {
        return SavedRestoreRect::Absent;
    };
    if rect[2] <= rect[0] || rect[3] <= rect[1] {
        return SavedRestoreRect::Unusable { monitor: None };
    }
    let Some([ox, oy]) = desktop.work_area_origin else {
        return SavedRestoreRect::Unusable { monitor: None };
    };
    // rcNormalPosition is in workspace coordinates: shift it by the primary
    // work-area origin (the save side's offset) ONLY to probe in screen space.
    // The rect planted at reveal stays verbatim.
    let screen = [rect[0] + ox, rect[1] + oy, rect[2] + ox, rect[3] + oy];
    match (desktop.monitor_for_rect)(screen) {
        Some(monitor) if restore_rect_fits(screen, &monitor) => SavedRestoreRect::Usable {
            restore: rect,
            screen,
        },
        monitor => SavedRestoreRect::Unusable { monitor },
    }
}

/// The host-neutral startup decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct StartupFit {
    /// The client size the hidden window is created with (logical). For a
    /// usable saved rect it is only a hint (the rect is planted at reveal);
    /// otherwise it is the fitted size, which the winit DPI guard seeds from.
    pub(in crate::app) inner_logical: [f32; 2],
    /// Centered outer top-left (physical) of a fitted window; `None` keeps the
    /// host's saved position hint, or the OS default when there is none.
    pub(in crate::app) centered_position: Option<[i32; 2]>,
    /// Show maximized at reveal: the saved flag, or a screen too small for
    /// the minimum size.
    pub(in crate::app) maximized: bool,
    /// The usable saved restore rect (verbatim) and its screen-space twin.
    pub(in crate::app) restore_rect: Option<([i32; 4], [i32; 4])>,
}

/// Decide the startup geometry. `has_position_hint` says whether the host has
/// a saved position that still lands on the desktop; a legacy placement (no
/// restore rect) keeps it, with its size clamped to the primary work area.
/// An unusable restore rect is refitted on its own monitor when that is still
/// connected, else on the primary, and centered: its position hint points at
/// the rejected rect.
pub(in crate::app) fn plan_startup_fit(
    placement: &WindowPlacement,
    has_position_hint: bool,
    default_inner: [f32; 2],
    min_inner: [f32; 2],
    desktop: &FitDesktop<'_>,
) -> StartupFit {
    let preferred = valid_inner_size(placement, min_inner).unwrap_or(default_inner);
    let (target, center) = match classify_restore_rect(placement.normal_rect_px, desktop) {
        SavedRestoreRect::Usable { restore, screen } => {
            return StartupFit {
                inner_logical: preferred,
                centered_position: None,
                maximized: placement.maximized,
                restore_rect: Some((restore, screen)),
            };
        }
        SavedRestoreRect::Unusable { monitor } => (monitor.or(desktop.primary), true),
        SavedRestoreRect::Absent => (desktop.primary, !has_position_hint),
    };
    let Some(monitor) = target else {
        // No work area known (the Win32 query failed): the pre-fit behaviour.
        return StartupFit {
            inner_logical: preferred,
            centered_position: None,
            maximized: placement.maximized,
            restore_rect: None,
        };
    };
    let fitted = fit_to_work_area(&monitor, preferred, min_inner);
    StartupFit {
        inner_logical: fitted.inner_logical,
        centered_position: center.then_some(fitted.outer_position),
        maximized: placement.maximized || fitted.maximized,
        restore_rect: None,
    }
}

/// The saved logical client size, when it is finite and not below the minimum.
pub(in crate::app) fn valid_inner_size(
    placement: &WindowPlacement,
    min_inner: [f32; 2],
) -> Option<[f32; 2]> {
    let [width, height] = placement.inner_size?;
    (width.is_finite() && height.is_finite() && width >= min_inner[0] && height >= min_inner[1])
        .then_some([width, height])
}

/// The primary monitor's work area (where an OS-default window appears).
#[cfg(windows)]
pub(in crate::app) fn primary_monitor_work_area() -> Option<MonitorWorkArea> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
    monitor_work_area(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

#[cfg(not(windows))]
pub(in crate::app) fn primary_monitor_work_area() -> Option<MonitorWorkArea> {
    None
}

/// The connected monitor a screen-space rect lands on, with its work area.
#[cfg(windows)]
pub(in crate::app) fn monitor_work_area_for_rect(rect: [i32; 4]) -> Option<MonitorWorkArea> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
    let rect = RECT {
        left: rect[0],
        top: rect[1],
        right: rect[2],
        bottom: rect[3],
    };
    monitor_work_area(unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) })
}

#[cfg(not(windows))]
pub(in crate::app) fn monitor_work_area_for_rect(_rect: [i32; 4]) -> Option<MonitorWorkArea> {
    None
}

/// `rcWork`, the effective DPI and the frame of a standard resizable,
/// captioned window (both hosts create one) at that DPI.
#[cfg(windows)]
fn monitor_work_area(
    monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR,
) -> Option<MonitorWorkArea> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
    use windows_sys::Win32::UI::HiDpi::{
        AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW};
    const BASE_DPI: u32 = 96;

    if monitor.is_null() {
        return None;
    }
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let (mut dpi, mut dpi_y) = (0u32, 0u32);
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) } < 0 || dpi == 0
    {
        dpi = BASE_DPI;
    }
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe {
        AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, 0, WS_EX_WINDOWEDGE, dpi)
    } == 0
    {
        return None;
    }
    let work = info.rcWork;
    Some(MonitorWorkArea {
        work: [work.left, work.top, work.right, work.bottom],
        scale: f64::from(dpi) / f64::from(BASE_DPI),
        frame: [frame.right - frame.left, frame.bottom - frame.top],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: [f32; 2] = [1280.0, 820.0];
    const MIN: [f32; 2] = [860.0, 560.0];

    /// The issue's laptop: 1920x1080 at 150 %, 72 px taskbar. Frame as
    /// measured there (1942x1286 outer around a 1920x1230 client).
    const LAPTOP: MonitorWorkArea = MonitorWorkArea {
        work: [0, 0, 1920, 1008],
        scale: 1.5,
        frame: [22, 56],
    };
    const DESKTOP_1440P: MonitorWorkArea = MonitorWorkArea {
        work: [0, 0, 2560, 1400],
        scale: 1.0,
        frame: [16, 39],
    };
    /// A large external monitor to the right of the laptop.
    const EXTERNAL_4K: MonitorWorkArea = MonitorWorkArea {
        work: [1920, 0, 5760, 2100],
        scale: 1.0,
        frame: [16, 39],
    };

    fn outer_rect(fitted: &FittedWindow, monitor: &MonitorWorkArea) -> [i32; 4] {
        let [x, y] = fitted.outer_position;
        let w =
            (f64::from(fitted.inner_logical[0]) * monitor.scale).round() as i32 + monitor.frame[0];
        let h =
            (f64::from(fitted.inner_logical[1]) * monitor.scale).round() as i32 + monitor.frame[1];
        [x, y, x + w, y + h]
    }

    fn nowhere(_: [i32; 4]) -> Option<MonitorWorkArea> {
        None
    }

    fn inside(rect: [i32; 4], work: [i32; 4]) -> bool {
        rect[0] >= work[0] && rect[1] >= work[1] && rect[2] <= work[2] && rect[3] <= work[3]
    }

    fn placement(normal_rect_px: Option<[i32; 4]>) -> WindowPlacement {
        WindowPlacement {
            inner_size: Some(DEFAULT),
            outer_position: None,
            outer_position_px: Some([76, 76]),
            normal_rect_px,
            maximized: false,
        }
    }

    #[test]
    fn default_size_is_fitted_and_centered_on_1080p_at_150_percent() {
        let fitted = fit_to_work_area(&LAPTOP, DEFAULT, MIN);
        assert_eq!(fitted.inner_logical, [1137.0, 567.0]);
        assert_eq!(fitted.outer_position, [96, 50]);
        assert!(!fitted.maximized);
        let outer = outer_rect(&fitted, &LAPTOP);
        assert_eq!(outer, [96, 50, 1824, 957]);
        assert!(inside(outer, LAPTOP.work));
        assert!(fitted.inner_logical[0] >= MIN[0] && fitted.inner_logical[1] >= MIN[1]);
    }

    #[test]
    fn default_size_is_kept_exactly_on_a_large_screen() {
        let fitted = fit_to_work_area(&DESKTOP_1440P, DEFAULT, MIN);
        assert_eq!(fitted.inner_logical, DEFAULT);
        assert_eq!(fitted.outer_position, [632, 270]);
        assert!(!fitted.maximized);
        assert!(inside(
            outer_rect(&fitted, &DESKTOP_1440P),
            DESKTOP_1440P.work
        ));
    }

    #[test]
    fn fitted_window_is_centered_in_an_offset_work_area() {
        // A monitor left of the primary with its taskbar docked on top.
        let left_monitor = MonitorWorkArea {
            work: [-1920, 40, 0, 1080],
            ..DESKTOP_1440P
        };
        let fitted = fit_to_work_area(&left_monitor, DEFAULT, MIN);
        assert_eq!(fitted.inner_logical, DEFAULT);
        assert_eq!(fitted.outer_position, [-1920 + 312, 40 + 90]);
        assert!(inside(
            outer_rect(&fitted, &left_monitor),
            left_monitor.work
        ));
    }

    #[test]
    fn screen_too_small_for_the_minimum_starts_maximized_at_the_minimum() {
        // 1366x768 at 125 %: 728 px of work area, 560 x 1.25 + title bar won't fit.
        let small = MonitorWorkArea {
            work: [0, 0, 1366, 728],
            scale: 1.25,
            frame: [20, 49],
        };
        let fitted = fit_to_work_area(&small, DEFAULT, MIN);
        assert!(fitted.maximized);
        assert_eq!(fitted.inner_logical, [967.0, 560.0]);
        assert!(fitted.inner_logical[0] >= MIN[0] && fitted.inner_logical[1] >= MIN[1]);
        // The taller-than-work-area restore rect is pinned to the top edge.
        assert_eq!(fitted.outer_position, [68, 0]);
    }

    #[test]
    fn minimum_that_fits_the_work_area_wins_over_the_share_without_maximizing() {
        // 90 % of 640 px leaves less than 560 logical, but 560 + frame fits.
        let short = MonitorWorkArea {
            work: [0, 0, 1280, 640],
            ..DESKTOP_1440P
        };
        let fitted = fit_to_work_area(&short, DEFAULT, MIN);
        assert!(!fitted.maximized);
        assert_eq!(fitted.inner_logical[1], MIN[1]);
        assert!(inside(outer_rect(&fitted, &short), short.work));
    }

    #[test]
    fn saved_rect_larger_than_its_monitor_does_not_fit() {
        // The issue's saved placement: 1942x1286 outer on a 1920x1008 work area.
        assert!(!restore_rect_fits([76, 76, 2018, 1362], &LAPTOP));
    }

    #[test]
    fn saved_rect_filling_the_work_area_with_invisible_borders_fits() {
        // Visible frame on the work-area edges; the invisible resize borders
        // (7 px at 100 %) overhang left, right and bottom.
        let work = MonitorWorkArea {
            work: [0, 0, 1920, 1040],
            scale: 1.0,
            frame: [16, 39],
        };
        assert!(restore_rect_fits([-7, 0, 1927, 1047], &work));
    }

    #[test]
    fn saved_rect_on_a_large_secondary_monitor_is_usable() {
        // 2400x1400 fits the external 4K monitor but not the laptop's work area.
        let on_external = |rect: [i32; 4]| Some(if rect[0] >= 1920 { EXTERNAL_4K } else { LAPTOP });
        let desktop = FitDesktop {
            work_area_origin: Some([0, 0]),
            primary: Some(LAPTOP),
            monitor_for_rect: &on_external,
        };
        let rect = [2000, 100, 4400, 1500];
        assert!(!restore_rect_fits(rect, &LAPTOP));
        assert_eq!(
            classify_restore_rect(Some(rect), &desktop),
            SavedRestoreRect::Usable {
                restore: rect,
                screen: rect
            }
        );
    }

    #[test]
    fn saved_rect_larger_than_its_monitor_is_unusable() {
        let laptop = |_: [i32; 4]| Some(LAPTOP);
        let desktop = FitDesktop {
            work_area_origin: Some([0, 0]),
            primary: Some(LAPTOP),
            monitor_for_rect: &laptop,
        };
        assert_eq!(
            classify_restore_rect(Some([76, 76, 2018, 1362]), &desktop),
            SavedRestoreRect::Unusable {
                monitor: Some(LAPTOP)
            }
        );
    }

    #[test]
    fn saved_rect_whose_monitor_is_gone_is_unusable() {
        let desktop = FitDesktop {
            work_area_origin: Some([0, 0]),
            primary: Some(LAPTOP),
            monitor_for_rect: &nowhere,
        };
        assert_eq!(
            classify_restore_rect(Some([2000, 100, 3280, 920]), &desktop),
            SavedRestoreRect::Unusable { monitor: None }
        );
        assert_eq!(
            classify_restore_rect(None, &desktop),
            SavedRestoreRect::Absent
        );
    }

    #[test]
    fn saved_rect_is_probed_in_screen_space_but_kept_verbatim() {
        // Top-docked taskbar: workspace (0,0) is screen (0,48).
        let seen = std::cell::Cell::new(None);
        let probe = |rect: [i32; 4]| {
            seen.set(Some(rect));
            Some(DESKTOP_1440P)
        };
        let desktop = FitDesktop {
            work_area_origin: Some([0, 48]),
            primary: Some(DESKTOP_1440P),
            monitor_for_rect: &probe,
        };
        assert_eq!(
            classify_restore_rect(Some([150, 120, 1430, 940]), &desktop),
            SavedRestoreRect::Usable {
                restore: [150, 120, 1430, 940],
                screen: [150, 168, 1430, 988]
            }
        );
        assert_eq!(seen.get(), Some([150, 168, 1430, 988]));
    }

    #[test]
    fn oversized_saved_placement_is_refitted_and_keeps_its_maximized_flag() {
        let laptop = |_: [i32; 4]| Some(LAPTOP);
        let desktop = FitDesktop {
            work_area_origin: Some([0, 0]),
            primary: Some(LAPTOP),
            monitor_for_rect: &laptop,
        };
        let saved = WindowPlacement {
            maximized: true,
            ..placement(Some([76, 76, 2018, 1362]))
        };
        let fit = plan_startup_fit(&saved, true, DEFAULT, MIN, &desktop);
        // The creation size is the fitted one, not the saved 1280x820.
        assert_eq!(fit.inner_logical, [1137.0, 567.0]);
        assert_eq!(fit.centered_position, Some([96, 50]));
        assert!(fit.maximized);
        assert_eq!(fit.restore_rect, None);
    }

    #[test]
    fn first_run_and_legacy_placements_are_fitted_to_the_primary() {
        let desktop = FitDesktop {
            work_area_origin: Some([0, 0]),
            primary: Some(LAPTOP),
            monitor_for_rect: &nowhere,
        };
        let first = plan_startup_fit(&WindowPlacement::default(), false, DEFAULT, MIN, &desktop);
        assert_eq!(first.inner_logical, [1137.0, 567.0]);
        assert_eq!(first.centered_position, Some([96, 50]));
        assert!(!first.maximized);
        // Legacy state (no restore rect) with a position hint: the hint stays,
        // the old oversized size is clamped.
        let legacy = plan_startup_fit(&placement(None), true, DEFAULT, MIN, &desktop);
        assert_eq!(legacy.inner_logical, [1137.0, 567.0]);
        assert_eq!(legacy.centered_position, None);
    }

    #[test]
    fn unknown_work_area_keeps_the_pre_fit_behaviour() {
        let desktop = FitDesktop {
            work_area_origin: None,
            primary: None,
            monitor_for_rect: &nowhere,
        };
        let fit = plan_startup_fit(&WindowPlacement::default(), false, DEFAULT, MIN, &desktop);
        assert_eq!(
            fit,
            StartupFit {
                inner_logical: DEFAULT,
                centered_position: None,
                maximized: false,
                restore_rect: None,
            }
        );
    }
}
