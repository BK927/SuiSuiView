use super::{viewer::ViewTargetSettle, SuiSuiViewApp, STATE_SAVE_DEBOUNCE};
use crate::core::state::WindowPlacement;
use egui::{self, Pos2, Rect, Vec2};
use std::time::{Duration, Instant};

const POSITION_EDGE_PADDING: f32 = 16.0;
const MIN_VISIBLE_EDGE: f32 = 80.0;
const SCALE_CHANGE_EPSILON: f32 = 0.01;
const DPI_ARTIFACT_RATIO_TOLERANCE: f32 = 0.08;
const DPI_ARTIFACT_MIN_DELTA_POINTS: f32 = 48.0;
const DPI_SIZE_GUARD_DURATION: Duration = Duration::from_millis(2_000);
const DPI_VIEW_TARGET_STABILITY_DELAY: Duration = Duration::from_millis(250);

pub(in crate::app) struct WindowDpiSizeGuard {
    previous_scale: f32,
    current_scale: f32,
    stable_size: [f32; 2],
    expires_at: Instant,
}

impl SuiSuiViewApp {
    pub(in crate::app) fn maintain_native_window_state(&mut self, ctx: &egui::Context) {
        if self.startup_reveal_pending {
            return;
        }
        self.sync_viewport_flags(ctx);
        self.ensure_window_position_visible(ctx);
        self.persist_window_placement_deferred(ctx);
    }

    pub(in crate::app) fn reveal_startup_window_after_first_frame(&mut self, ctx: &egui::Context) {
        if take_startup_reveal_request(&mut self.startup_reveal_pending) {
            crate::startup_window::reveal_main_windows();
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
    }

    fn sync_viewport_flags(&mut self, ctx: &egui::Context) {
        let (egui_maximized, egui_fullscreen) = ctx.input(|input| {
            let viewport = input.viewport();
            (viewport.maximized, viewport.fullscreen)
        });
        if let Some(fullscreen) = egui_fullscreen {
            self.fullscreen = fullscreen;
        }
        // egui/winit reports `viewport.maximized` as `None` on Windows in this
        // host, so `self.maximized` would desync from the OS — e.g. after a
        // maximized launch the first ToggleMaximized would send a no-op
        // Maximized(true) instead of restoring. Fall back to the native Win32
        // read when egui has no value.
        if let Some(maximized) = egui_maximized
            .or_else(|| native_window_state(ctx.pixels_per_point()).map(|state| state.maximized))
        {
            self.maximized = maximized;
        }
    }

    fn ensure_window_position_visible(&mut self, ctx: &egui::Context) {
        if self.window_position_checked {
            return;
        }

        let (outer_rect, monitor_size, minimized, maximized, fullscreen) = ctx.input(|input| {
            let viewport = input.viewport();
            (
                viewport.outer_rect,
                viewport.monitor_size,
                viewport.minimized,
                viewport.maximized,
                viewport.fullscreen,
            )
        });
        if minimized == Some(true) || maximized == Some(true) || fullscreen == Some(true) {
            self.window_position_checked = true;
            return;
        }

        let Some(outer_rect) = outer_rect else {
            return;
        };
        let Some(monitor_size) = monitor_size else {
            return;
        };
        if monitor_size.x <= MIN_VISIBLE_EDGE || monitor_size.y <= MIN_VISIBLE_EDGE {
            return;
        }

        if let Some(position) = clamped_window_position(outer_rect, monitor_size) {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
        }
        self.window_position_checked = true;
    }

    fn persist_window_placement_deferred(&mut self, ctx: &egui::Context) {
        let Some(placement) = self.current_window_placement(ctx) else {
            return;
        };
        if self.store.update_window_placement_deferred(placement) {
            self.pending_state_save_at = Some(Instant::now() + STATE_SAVE_DEBOUNCE);
            self.egui_ctx.request_repaint_after(STATE_SAVE_DEBOUNCE);
        }
    }

    fn current_window_placement(&mut self, ctx: &egui::Context) -> Option<WindowPlacement> {
        let (inner_rect, outer_rect, minimized, maximized, fullscreen, native_pixels_per_point) =
            ctx.input(|input| {
                let viewport = input.viewport();
                (
                    viewport.inner_rect,
                    viewport.outer_rect,
                    viewport.minimized,
                    viewport.maximized,
                    viewport.fullscreen,
                    viewport.native_pixels_per_point,
                )
            });
        let native = native_window_state(ctx.pixels_per_point());
        // The window is created hidden and revealed only after the first present
        // (see the winit host). Persisting before the reveal would capture the
        // still-hidden window and race the reveal's SW_SHOWMAXIMIZED, so gate all
        // writes until Win32 reports the window visible. Non-Windows: `native` is
        // `None`, so this never gates.
        if native.is_some_and(|state| !state.visible) {
            return None;
        }
        let is_minimized = minimized == Some(true) || native.is_some_and(|state| state.minimized);
        if is_minimized || fullscreen == Some(true) || self.fullscreen {
            return None;
        }

        let now = Instant::now();
        self.observe_window_scale(native_pixels_per_point, now);

        let mut placement = self.store.window_placement().clone();
        placement.maximized = maximized
            .or(native.map(|state| state.maximized))
            .unwrap_or(placement.maximized);

        // Update the restore position from the native (rcNormalPosition-derived)
        // read *before* the maximized early-return: the restore position stays
        // valid while maximized, so it must stay saveable. inner_size, by
        // contrast, is frozen while maximized (handled after the return).
        //
        // egui's `outer_rect` is preferred when present, but only while NOT
        // maximized: today egui leaves it None on Windows (so the native value
        // wins), but if a future upgrade populates ViewportInfo it would report
        // the MAXIMIZED rect while maximized, poisoning the restore-position hint.
        // rcNormalPosition (the native value) is the restore rect in both cases.
        let outer_position = (!placement.maximized)
            .then_some(outer_rect)
            .flatten()
            .map(|rect| rect.min)
            .or_else(|| native.and_then(|state| state.outer_position_points));
        if let Some(position) = outer_position {
            if position.x.is_finite() && position.y.is_finite() {
                placement.outer_position = Some(round_pos(position));
            }
        }
        // egui reports no physical geometry on Windows, so the scale-free
        // physical position comes solely from the native Win32 read.
        if let Some(position_px) = native.and_then(|state| state.outer_position_px) {
            placement.outer_position_px = Some(position_px);
        }
        // The authoritative restore rect, saved verbatim (workspace coordinates,
        // no translation) for a SetWindowPlacement round-trip at next launch. Like
        // the position above, it stays valid — and saveable — while maximized.
        if let Some(rect) = native.map(|state| state.normal_rect_px) {
            placement.normal_rect_px = Some(rect);
        }

        if placement.maximized {
            return Some(placement);
        }

        let inner_size = inner_rect
            .map(|rect| rect.size())
            .unwrap_or_else(|| ctx.screen_rect().size());
        if inner_size.x.is_finite()
            && inner_size.y.is_finite()
            && inner_size.x > 0.0
            && inner_size.y > 0.0
        {
            self.suspend_dpi_artifact_size_save_if_needed(inner_size, now);
            placement.inner_size = Some(self.inner_size_for_persistence(inner_size, now));
        }

        placement.inner_size.map(|_| placement)
    }

    fn observe_window_scale(&mut self, scale: Option<f32>, now: Instant) {
        let Some(current_scale) = valid_scale(scale) else {
            return;
        };
        if scale_changed(
            self.window_last_native_pixels_per_point,
            Some(current_scale),
        ) {
            self.window_size_save_block_until = Some(now + DPI_SIZE_GUARD_DURATION);
            self.view_target_update_block_until = Some(now + DPI_VIEW_TARGET_STABILITY_DELAY);
            self.session.view_target_settle = ViewTargetSettle::default();
            self.egui_ctx
                .request_repaint_after(DPI_VIEW_TARGET_STABILITY_DELAY);
            if let Some(previous_scale) = self.window_last_native_pixels_per_point {
                self.window_dpi_size_guard =
                    self.window_stable_inner_size
                        .map(|stable_size| WindowDpiSizeGuard {
                            previous_scale,
                            current_scale,
                            stable_size,
                            expires_at: now + DPI_SIZE_GUARD_DURATION,
                        });
            }
        }
        self.window_last_native_pixels_per_point = Some(current_scale);
    }

    fn suspend_dpi_artifact_size_save_if_needed(&mut self, current_size: Vec2, now: Instant) {
        if self.window_dpi_size_guard.as_ref().is_some_and(|guard| {
            now > guard.expires_at || size_close_to(guard.stable_size, current_size)
        }) {
            self.window_dpi_size_guard = None;
            return;
        }

        let Some(guard) = self.window_dpi_size_guard.as_mut() else {
            return;
        };
        if !looks_like_dpi_size_artifact(
            guard.previous_scale,
            guard.current_scale,
            guard.stable_size,
            current_size,
        ) {
            return;
        }

        self.window_size_save_block_until = Some(guard.expires_at);
    }

    fn inner_size_for_persistence(&mut self, current_size: Vec2, now: Instant) -> [f32; 2] {
        let suspended = self
            .window_size_save_block_until
            .is_some_and(|block_until| now < block_until);
        if !suspended {
            self.window_size_save_block_until = None;
        }
        let (size, stable_size) = persistent_inner_size(
            self.window_stable_inner_size,
            self.store.window_placement().inner_size,
            current_size,
            suspended,
        );
        self.window_stable_inner_size = stable_size;
        size
    }
}

fn round_vec2(value: Vec2) -> [f32; 2] {
    [value.x.round(), value.y.round()]
}

fn round_pos(value: Pos2) -> [f32; 2] {
    [value.x.round(), value.y.round()]
}

#[derive(Clone, Copy)]
struct NativeWindowState {
    minimized: bool,
    maximized: bool,
    visible: bool,
    /// Raw `rcNormalPosition` (restore rect) in workspace coordinates, saved
    /// verbatim for a Set/GetWindowPlacement round-trip. No offset is applied.
    normal_rect_px: [i32; 4],
    outer_position_points: Option<Pos2>,
    outer_position_px: Option<[i32; 2]>,
}

/// The main window's handle once known: set by a host that creates the
/// window itself, otherwise found by winit's class name on first use.
#[cfg(windows)]
static MAIN_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Lets a host that owns window creation name its main window, so the native
/// state reads below do not depend on winit's window class. `0` forgets it.
#[cfg(windows)]
pub(in crate::app) fn set_main_window_handle(hwnd: isize) {
    MAIN_HWND.store(hwnd, std::sync::atomic::Ordering::Relaxed);
}

/// The main window under either host: the handle a host registered, else
/// winit's window found by its class name. Native dialogs the main window
/// owns (printing) take it from here. Any thread may call it.
#[cfg(windows)]
pub(in crate::app) fn main_window_handle() -> Option<isize> {
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId,
    };

    const MAIN_WINDOW_CLASS: &str = "Window Class";

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> i32 {
        let found = &mut *(lparam as *mut (u32, HWND));
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == found.0 {
            let mut buffer = [0u16; 64];
            let len = GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
            let len = usize::try_from(len).unwrap_or(0);
            if buffer[..len]
                .iter()
                .copied()
                .eq(MAIN_WINDOW_CLASS.encode_utf16())
            {
                found.1 = hwnd;
                return 0;
            }
        }
        1
    }

    let hwnd = MAIN_HWND.load(Ordering::Relaxed);
    if hwnd != 0 {
        return Some(hwnd);
    }
    let mut found: (u32, HWND) = (std::process::id(), std::ptr::null_mut());
    unsafe {
        EnumWindows(Some(collect), &mut found as *mut _ as LPARAM);
    }
    if found.1.is_null() {
        return None;
    }
    MAIN_HWND.store(found.1 as isize, Ordering::Relaxed);
    Some(found.1 as isize)
}

// egui/winit (0.32) leaves `ViewportInfo` geometry and minimized/maximized
// flags as `None` on Windows here, so the egui-blessed read path cannot observe
// the window. Read the live state from Win32 instead, reproducing the same
// logical-point coordinate space egui would have reported (physical / ppp).
//
// Uses GetWindowPlacement rather than GetWindowRect + IsZoomed/IsIconic:
// GetWindowRect returns the *current* rect, so any instant where the window sits
// at a maximized-sized rect without the WS_MAXIMIZE style (e.g. mid-restore, or
// pre-reveal) would be persisted as normal geometry — the exact bug that saved
// the maximized rect as the "normal" placement. GetWindowPlacement exposes the
// restore rect (`rcNormalPosition`) and the true show state, both valid even
// while maximized.
#[cfg(windows)]
fn native_window_state(ppp: f32) -> Option<NativeWindowState> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, IsWindowVisible, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, WINDOWPLACEMENT,
    };

    let hwnd = main_window_handle()? as HWND;

    let mut placement = unsafe { std::mem::zeroed::<WINDOWPLACEMENT>() };
    placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    if unsafe { GetWindowPlacement(hwnd, &mut placement) } == 0 {
        return None;
    }
    // `showCmd` is u32 in windows-sys; the SW_* constants are i32.
    let show_cmd = placement.showCmd as i32;
    let minimized = show_cmd == SW_SHOWMINIMIZED;
    let maximized = show_cmd == SW_SHOWMAXIMIZED;
    let visible = unsafe { IsWindowVisible(hwnd) } != 0;

    // The restore rect, saved verbatim in workspace coordinates for a
    // Set/GetWindowPlacement round-trip on the restore side (no translation).
    let normal_rect_px = [
        placement.rcNormalPosition.left,
        placement.rcNormalPosition.top,
        placement.rcNormalPosition.right,
        placement.rcNormalPosition.bottom,
    ];
    // Restore-rect origin, in workspace coordinates.
    let normal = [
        placement.rcNormalPosition.left,
        placement.rcNormalPosition.top,
    ];

    // `rcNormalPosition` is in *workspace* coordinates, which diverge from screen
    // coordinates only when an appbar (the taskbar) is docked to the top or left
    // edge of the primary monitor. The legacy `outer_position*` fields want screen
    // coordinates, so shift by the primary work-area origin (the definitional
    // offset). This is only for the legacy/hint fields — `normal_rect_px` above is
    // the authoritative value and is never translated.
    //
    // If the query fails the screen position is unknown, so withhold it and let
    // the caller keep the stored value; otherwise the offset resolves the restore
    // position even while maximized — the point of GetWindowPlacement.
    let outer_position_px = apply_workspace_offset(normal, primary_work_area_origin());
    // The physical position is scale-free and stored as-is; the logical position
    // is only meaningful when the current scale is known.
    let outer_position_points = outer_position_px.and_then(|[x, y]| {
        (ppp.is_finite() && ppp > 0.0).then(|| egui::pos2(x as f32 / ppp, y as f32 / ppp))
    });

    Some(NativeWindowState {
        minimized,
        maximized,
        visible,
        normal_rect_px,
        outer_position_points,
        outer_position_px,
    })
}

#[cfg(not(windows))]
fn native_window_state(_ppp: f32) -> Option<NativeWindowState> {
    None
}

/// The primary monitor's work-area origin (top-left) — the deterministic offset
/// between workspace and screen coordinates. `None` when the query fails.
///
/// Shared by the save side (translating the legacy `outer_position*` hint fields)
/// and the restore side (probing whether a saved restore rect still lands on a
/// connected monitor). An earlier save-side version learned this offset
/// empirically from `GetWindowRect - rcNormalPosition` while showCmd was
/// SW_SHOWNORMAL; that was unsound — Aero Snap (drag-to-edge, Win+Arrow, vertical
/// maximize) and mid-drag mixed-DPI storms hold showCmd at SW_SHOWNORMAL while
/// GetWindowRect (the snapped/current rect) diverges from rcNormalPosition (the
/// pre-snap restore rect), poisoning the cached offset. The work-area origin is
/// the definitional value and needs no such heuristic.
#[cfg(windows)]
pub(in crate::app) fn primary_work_area_origin() -> Option<[i32; 2]> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA};

    let mut work_area = unsafe { std::mem::zeroed::<RECT>() };
    (unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            &mut work_area as *mut RECT as *mut core::ffi::c_void,
            0,
        )
    } != 0)
        .then_some([work_area.left, work_area.top])
}

#[cfg(not(windows))]
pub(in crate::app) fn primary_work_area_origin() -> Option<[i32; 2]> {
    None
}

/// Apply the workspace->screen offset (the primary monitor's work-area origin)
/// to a restore-rect origin. `offset` is `None` only when the work-area query
/// failed; with no offset the screen position is unknown and callers keep the
/// stored value.
fn apply_workspace_offset(normal_top_left: [i32; 2], offset: Option<[i32; 2]>) -> Option<[i32; 2]> {
    let [ox, oy] = offset?;
    Some([normal_top_left[0] + ox, normal_top_left[1] + oy])
}

fn take_startup_reveal_request(pending: &mut bool) -> bool {
    let should_reveal = *pending;
    *pending = false;
    should_reveal
}

fn valid_scale(scale: Option<f32>) -> Option<f32> {
    scale.filter(|scale| scale.is_finite() && *scale > 0.0)
}

fn scale_changed(previous: Option<f32>, current: Option<f32>) -> bool {
    let (Some(previous), Some(current)) = (valid_scale(previous), valid_scale(current)) else {
        return false;
    };
    (previous - current).abs() > SCALE_CHANGE_EPSILON
}

fn persistent_inner_size(
    stable_size: Option<[f32; 2]>,
    stored_size: Option<[f32; 2]>,
    current_size: Vec2,
    suspended: bool,
) -> ([f32; 2], Option<[f32; 2]>) {
    let current = round_vec2(current_size);
    if suspended {
        return (stable_size.or(stored_size).unwrap_or(current), stable_size);
    }
    (current, Some(current))
}

fn looks_like_dpi_size_artifact(
    previous_scale: f32,
    current_scale: f32,
    stable_size: [f32; 2],
    current_size: Vec2,
) -> bool {
    let (Some(previous_scale), Some(current_scale)) = (
        valid_scale(Some(previous_scale)),
        valid_scale(Some(current_scale)),
    ) else {
        return false;
    };
    let expected_ratio = previous_scale / current_scale;
    if !expected_ratio.is_finite() || (expected_ratio - 1.0).abs() <= SCALE_CHANGE_EPSILON {
        return false;
    }

    let stable = Vec2::new(stable_size[0], stable_size[1]);
    if stable.x <= 0.0 || stable.y <= 0.0 || current_size.x <= 0.0 || current_size.y <= 0.0 {
        return false;
    }

    let delta_x = (current_size.x - stable.x).abs();
    let delta_y = (current_size.y - stable.y).abs();
    if delta_x < DPI_ARTIFACT_MIN_DELTA_POINTS || delta_y < DPI_ARTIFACT_MIN_DELTA_POINTS {
        return false;
    }

    let x_ratio = current_size.x / stable.x;
    let y_ratio = current_size.y / stable.y;
    (x_ratio - expected_ratio).abs() <= DPI_ARTIFACT_RATIO_TOLERANCE
        && (y_ratio - expected_ratio).abs() <= DPI_ARTIFACT_RATIO_TOLERANCE
}

fn size_close_to(stable_size: [f32; 2], current_size: Vec2) -> bool {
    (current_size.x - stable_size[0]).abs() <= 4.0 && (current_size.y - stable_size[1]).abs() <= 4.0
}

fn clamped_window_position(outer_rect: Rect, monitor_size: Vec2) -> Option<Pos2> {
    let mut position = outer_rect.min;
    let max_x =
        (monitor_size.x - outer_rect.width() - POSITION_EDGE_PADDING).max(POSITION_EDGE_PADDING);
    let max_y =
        (monitor_size.y - outer_rect.height() - POSITION_EDGE_PADDING).max(POSITION_EDGE_PADDING);

    if outer_rect.right() < MIN_VISIBLE_EDGE {
        position.x = POSITION_EDGE_PADDING;
    } else if outer_rect.left() > monitor_size.x - MIN_VISIBLE_EDGE {
        position.x = max_x;
    }

    if outer_rect.bottom() < MIN_VISIBLE_EDGE {
        position.y = POSITION_EDGE_PADDING;
    } else if outer_rect.top() > monitor_size.y - MIN_VISIBLE_EDGE {
        position.y = max_y;
    }

    (position != outer_rect.min).then_some(position)
}

#[cfg(test)]
mod tests {
    use super::{
        apply_workspace_offset, clamped_window_position, looks_like_dpi_size_artifact,
        persistent_inner_size, scale_changed, size_close_to, take_startup_reveal_request,
    };
    use egui::{pos2, vec2, Rect};

    #[test]
    fn clamped_window_position_keeps_visible_window() {
        let rect = Rect::from_min_size(pos2(100.0, 120.0), vec2(640.0, 480.0));

        assert_eq!(clamped_window_position(rect, vec2(1920.0, 1080.0)), None);
    }

    #[test]
    fn clamped_window_position_recovers_offscreen_window() {
        let rect = Rect::from_min_size(pos2(2200.0, 1400.0), vec2(640.0, 480.0));

        assert_eq!(
            clamped_window_position(rect, vec2(1920.0, 1080.0)),
            Some(pos2(1264.0, 584.0))
        );
    }

    #[test]
    fn scale_change_is_detected_from_native_pixels_per_point() {
        assert!(scale_changed(Some(1.0), Some(1.5)));
        assert!(!scale_changed(Some(1.0), Some(1.005)));
        assert!(!scale_changed(None, Some(1.5)));
    }

    #[test]
    fn persistent_inner_size_uses_stable_size_while_suspended() {
        assert_eq!(
            persistent_inner_size(
                Some([1200.0, 800.0]),
                Some([1100.0, 700.0]),
                vec2(1800.0, 1200.0),
                true,
            ),
            ([1200.0, 800.0], Some([1200.0, 800.0]))
        );
    }

    #[test]
    fn persistent_inner_size_falls_back_to_stored_size_while_suspended() {
        assert_eq!(
            persistent_inner_size(None, Some([1100.0, 700.0]), vec2(1800.0, 1200.0), true),
            ([1100.0, 700.0], None)
        );
    }

    #[test]
    fn persistent_inner_size_accepts_current_size_when_not_suspended() {
        assert_eq!(
            persistent_inner_size(Some([1200.0, 800.0]), None, vec2(1500.0, 900.0), false),
            ([1500.0, 900.0], Some([1500.0, 900.0]))
        );
    }

    #[test]
    fn startup_reveal_request_is_one_shot() {
        let mut pending = true;

        assert!(take_startup_reveal_request(&mut pending));
        assert!(!pending);
        assert!(!take_startup_reveal_request(&mut pending));
    }

    #[test]
    fn dpi_artifact_detection_matches_high_to_low_scale_growth() {
        assert!(looks_like_dpi_size_artifact(
            1.75,
            1.25,
            [1280.0, 820.0],
            vec2(1792.0, 1148.0)
        ));
    }

    #[test]
    fn dpi_artifact_detection_ignores_ordinary_resize() {
        assert!(!looks_like_dpi_size_artifact(
            1.75,
            1.25,
            [1280.0, 820.0],
            vec2(1380.0, 860.0)
        ));
    }

    #[test]
    fn dpi_artifact_detection_ignores_tiny_scale_delta() {
        assert!(!looks_like_dpi_size_artifact(
            1.25,
            1.255,
            [1280.0, 820.0],
            vec2(1275.0, 817.0)
        ));
    }

    #[test]
    fn workspace_offset_shifts_restore_origin_by_work_area_origin() {
        // Bottom/right taskbar: work-area origin (0, 0) leaves the origin as-is.
        assert_eq!(
            apply_workspace_offset([120, 90], Some([0, 0])),
            Some([120, 90])
        );
        // Top-docked taskbar: work-area origin (0, 48) shifts into screen space.
        assert_eq!(apply_workspace_offset([0, 0], Some([0, 48])), Some([0, 48]));
    }

    #[test]
    fn workspace_offset_withheld_when_work_area_query_fails() {
        assert_eq!(apply_workspace_offset([120, 90], None), None);
    }

    #[test]
    fn stable_size_close_check_allows_small_rounding_drift() {
        assert!(size_close_to([1280.0, 820.0], vec2(1277.0, 823.0)));
        assert!(!size_close_to([1280.0, 820.0], vec2(1270.0, 823.0)));
    }
}
