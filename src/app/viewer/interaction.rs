use super::model::smart_spread_anchor;
use super::{ViewMode, SPREAD_GAP_POINTS};
use crate::app::commands::command_for_mouse_gesture;
use crate::app::{perf, ui, SuiSuiViewApp};
use crate::core::effects::transformed_page_size;
use crate::core::state::{FitMode, MouseGesture, ReadingDirection, WheelMode};
use crate::core::worker::{
    clamp_navigation_target_long_edge, clamp_target_long_edge, NavigationDirection,
};
use egui::{self, Align2, Color32, Rect, Vec2};
use std::time::{Duration, Instant};

mod wheel;

pub(in crate::app) use wheel::WHEEL_ZOOM_DELTA_EPSILON;
use wheel::{route_wheel_scroll, WheelBehavior, WheelScrollRoute};

/// How long the page viewport (page rect x pixels-per-point) must hold steady
/// before an exact display-sized target is applied. During a resize drag the
/// viewport keeps changing, so the timer keeps restarting and the existing
/// prepared target stays frozen (scaled by the sampler); once the drag settles
/// the exact new target is applied in a single re-prepare burst.
const VIEW_TARGET_SETTLE_DELAY: Duration = Duration::from_millis(250);

struct PageArrow {
    on_left: bool,
    direction: NavigationDirection,
    button: Rect,
}

impl SuiSuiViewApp {
    /// The page arrow shown for the pointer's place in the viewer.
    fn page_arrow(&self, ctx: &egui::Context, rect: Rect) -> Option<PageArrow> {
        if !self.settings.show_page_arrows
            || self.session.source.is_none()
            || self.delete_in_progress()
        {
            return None;
        }
        let pointer_pos = ctx.pointer_hover_pos().filter(|pos| rect.contains(*pos))?;
        let zone_width = rect.width().clamp(56.0, 96.0);
        let on_left = if pointer_pos.x <= rect.left() + zone_width {
            true
        } else if pointer_pos.x >= rect.right() - zone_width {
            false
        } else {
            return None;
        };
        // Beside a spread read from the right the next pages lie to the left, as
        // the seek bar shows them. The keys keep their documented meaning.
        let mirrored = self.view_mode.reading_direction() == Some(ReadingDirection::RightToLeft);
        let x = if on_left {
            rect.left() + 42.0
        } else {
            rect.right() - 42.0
        };
        Some(PageArrow {
            on_left,
            direction: if on_left == mirrored {
                NavigationDirection::Forward
            } else {
                NavigationDirection::Backward
            },
            button: Rect::from_center_size(egui::pos2(x, rect.center().y), egui::vec2(52.0, 76.0)),
        })
    }

    /// The page arrow clicked in this pass. The arrow is painted, not a
    /// widget, so it goes by the viewer's own click: a dialog or window above
    /// the arrow takes that click instead. The position comes from the response
    /// because egui has already forgotten `press_origin` when a click completes;
    /// the arrows compared against it and never reacted to a click.
    fn clicked_page_arrow(
        &self,
        ctx: &egui::Context,
        viewer: &egui::Response,
    ) -> Option<NavigationDirection> {
        let clicked_at = viewer
            .clicked()
            .then(|| viewer.interact_pointer_pos())
            .flatten()?;
        let arrow = self.page_arrow(ctx, viewer.rect)?;
        arrow.button.contains(clicked_at).then_some(arrow.direction)
    }

    pub(in crate::app) fn paint_page_arrows(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        viewer: &egui::Response,
    ) {
        let Some(arrow) = self.page_arrow(ctx, viewer.rect) else {
            return;
        };
        let icon = if arrow.on_left {
            ui::icons::CHEVRON_LEFT
        } else {
            ui::icons::CHEVRON_RIGHT
        };
        painter.rect_filled(
            arrow.button,
            8.0,
            Color32::from_rgba_unmultiplied(18, 20, 24, 180),
        );
        painter.text(
            arrow.button.center(),
            Align2::CENTER_CENTER,
            icon,
            ui::icons::icon_font(ui::icons::IconStyle::Regular, 32.0),
            ui::theme::TEXT_PRIMARY,
        );
        match self.clicked_page_arrow(ctx, viewer) {
            Some(NavigationDirection::Forward) => self.next_page(),
            Some(NavigationDirection::Backward) => self.previous_page(),
            None => {}
        }
    }

    pub(super) fn update_target_long_edge(&mut self, ctx: &egui::Context, viewport: Vec2) {
        if self.session.source.is_none() || self.delete_in_progress() {
            return;
        }

        if self.view_target_update_is_blocked(ctx) {
            return;
        }

        let page_viewport = self.page_viewport_for_target(viewport);
        let pixels_per_point = ctx.pixels_per_point();
        let signature = ViewTargetSignature::new(
            self.fit_mode,
            self.view_mode,
            page_viewport,
            pixels_per_point,
        );
        let previous_intent = self.current_prepared_target_intent();
        let next = self.target_long_edge_for(page_viewport, pixels_per_point);
        let next_intent = self.prepared_target_intent_for_target(next);
        if next == self.session.target_long_edge {
            self.session.view_target_settle.pending = None;
            self.session.view_target_settle.applied = Some(signature);
            return;
        }

        // Freeze the target while the page viewport is still in motion (e.g. a
        // resize drag) and only settle to the exact new size once it has held
        // steady for `VIEW_TARGET_SETTLE_DELAY`. The debounce is bypassed when
        // the change is not driven by viewport motion: the first prepare, a fit
        // or view mode switch, and page turns that keep the same viewport but
        // change the source pages.
        let now = Instant::now();
        if !self.view_target_change_applies_immediately(signature) {
            if let Some(remaining) =
                view_target_settle_wait(&mut self.session.view_target_settle.pending, next, now)
            {
                self.record_view_target_update(ctx, viewport, "settle_wait", next);
                ctx.request_repaint_after(remaining);
                return;
            }
        }

        let leaving_high_target_intent = previous_intent.keeps_exact_prefetch_lightweight()
            && !next_intent.keeps_exact_prefetch_lightweight();
        self.record_view_target_update(ctx, viewport, "apply", next);
        self.session.target_long_edge = next;
        self.session.view_target_settle.pending = None;
        self.session.view_target_settle.applied = Some(signature);
        if leaving_high_target_intent {
            self.schedule_original_inspection_cache_cleanup(ctx);
        }
        // Turns still waiting are asked for again at the new size. The page just
        // turned to may be what changed it, with the next turn queued behind.
        self.refresh_worker_prefetch();
        self.request_adjacent_seed_prefetch();
        ctx.request_repaint();
    }

    /// Whether the pending target change should skip the settle debounce and
    /// apply on this frame: the first prepared target (`applied` is `None`), a
    /// fit/view mode change, or a page turn (same viewport, different source
    /// pages) — none of which are the resize-motion case the debounce guards.
    fn view_target_change_applies_immediately(&self, signature: ViewTargetSignature) -> bool {
        match self.session.view_target_settle.applied {
            None => true,
            Some(applied) => {
                applied.mode != signature.mode || applied.viewport == signature.viewport
            }
        }
    }

    fn record_view_target_update(
        &self,
        ctx: &egui::Context,
        viewport: Vec2,
        reason: &'static str,
        next: u32,
    ) {
        perf::record_target_long_edge_update(
            reason,
            self.session.current_page,
            self.session.target_long_edge,
            next,
            viewport.x.round().max(1.0) as u32,
            viewport.y.round().max(1.0) as u32,
            (ctx.pixels_per_point() * 1000.0).round().max(1.0) as u32,
        );
    }

    fn view_target_update_is_blocked(&mut self, ctx: &egui::Context) -> bool {
        // The size of the restored window would have the first page decoded
        // smaller, and shown softer, just before the maximized size asks for
        // it again. The host draws once more right after the reveal.
        if self.awaiting_maximized_reveal {
            return true;
        }
        let Some(block_until) = self.view_target_update_block_until else {
            return false;
        };
        let now = Instant::now();
        if now < block_until {
            ctx.request_repaint_after(block_until.saturating_duration_since(now));
            return true;
        }
        self.view_target_update_block_until = None;
        false
    }

    fn page_viewport_for_target(&self, viewport: Vec2) -> Vec2 {
        if self.page_viewport_count_for_target() <= 1 {
            viewport
        } else {
            Vec2::new((viewport.x - SPREAD_GAP_POINTS).max(1.0) * 0.5, viewport.y)
        }
    }

    pub(in crate::app) fn target_long_edge_for(
        &self,
        page_viewport: Vec2,
        pixels_per_point: f32,
    ) -> u32 {
        // In the strip the column IS the display width: size the decode target as
        // fit-width against a column-wide viewport, regardless of the user-facing
        // fit mode, so narrow columns don't over-decode nor Manual under-decode.
        if self.view_mode == ViewMode::VerticalStrip {
            let column = self.strip_column_width(page_viewport);
            return target_long_edge_for_view(
                FitMode::FitWidth,
                1.0,
                Vec2::new(column, page_viewport.y),
                pixels_per_point,
                &self.visible_original_page_sizes(),
            );
        }
        target_long_edge_for_view(
            self.fit_mode,
            self.session.manual_zoom,
            page_viewport,
            pixels_per_point,
            &self.visible_original_page_sizes(),
        )
    }

    /// As the pages lie on screen: a rotated page fits the viewer's width with
    /// what is its height in the file.
    fn visible_original_page_sizes(&self) -> Vec<OriginalPageSize> {
        let transform = self.session.effects.transform;
        self.visible_page_indices()
            .into_iter()
            .filter_map(|index| {
                let metrics = self.page_metrics_at(index)?;
                let size = transformed_page_size(metrics.width, metrics.height, transform);
                Some(OriginalPageSize {
                    width: size.x,
                    height: size.y,
                })
            })
            .collect()
    }

    pub(in crate::app) fn page_viewport_count_for_target(&self) -> usize {
        if !self.view_mode.is_smart() {
            return self.view_mode.step();
        }
        let Some(source) = self.session.source.as_ref() else {
            return 2;
        };
        let page_count = source.page_count();
        if page_count == 0 {
            return 1;
        }
        let page = self.session.current_page.min(page_count - 1);
        // The same grid as `smart_spread_indices_for`, whose lone cover needs
        // no partner either.
        let phase = self.smart_phase_for(page);
        if page < usize::from(phase.min(1)) {
            return 1;
        }
        let anchor = smart_spread_anchor(page, phase);
        let Some(next) = anchor.checked_add(1).filter(|next| *next < page_count) else {
            return 1;
        };
        if self.page_metrics_at(anchor).is_some() && self.page_metrics_at(next).is_some() {
            self.smart_spread_indices_for(page, page_count).len()
        } else {
            2
        }
    }

    pub(super) fn handle_viewer_pointer(&mut self, ui: &egui::Ui, response: &egui::Response) {
        if self.delete_in_progress() {
            return;
        }
        self.sync_wheel_view_mode(ui);
        if self.view_mode == ViewMode::VerticalStrip {
            if Self::wheel_reaches_viewer(response) {
                let (scroll_y, ctrl, zoom_delta) = ui.input(|input| {
                    (
                        input.raw_scroll_delta.y,
                        input.modifiers.ctrl,
                        input.zoom_delta(),
                    )
                });
                if !ctrl && (zoom_delta - 1.0).abs() < WHEEL_ZOOM_DELTA_EPSILON && scroll_y != 0.0 {
                    self.begin_wheel_behavior(ui, WheelBehavior::DirectScroll);
                }
            }
            self.handle_strip_pointer(ui, response);
            return;
        }
        // Two quick clicks on an arrow are two page turns.
        if response.double_clicked() && self.clicked_page_arrow(ui.ctx(), response).is_none() {
            if let Some(command) =
                command_for_mouse_gesture(MouseGesture::DoubleClick, &self.settings)
            {
                self.apply_command(ui.ctx(), command);
            }
        }

        if response.middle_clicked() {
            let gesture = if ui.input(|input| input.modifiers.ctrl) {
                MouseGesture::CtrlMiddleClick
            } else {
                MouseGesture::MiddleClick
            };
            if let Some(command) = command_for_mouse_gesture(gesture, &self.settings) {
                self.apply_command(ui.ctx(), command);
            }
        }

        if response.dragged() {
            self.session.pan += ui.input(|input| input.pointer.delta());
        }

        if !Self::wheel_reaches_viewer(response) {
            return;
        }

        let (scroll_y, ctrl, zoom_delta) = ui.input(|input| {
            (
                input.raw_scroll_delta.y,
                input.modifiers.ctrl,
                input.zoom_delta(),
            )
        });
        if ctrl {
            self.apply_wheel_gesture_steps(ui, response.rect, scroll_y, zoom_delta);
        } else if (zoom_delta - 1.0).abs() >= WHEEL_ZOOM_DELTA_EPSILON {
            // Trackpad pinch arrives as a zoom factor without the ctrl modifier.
            self.apply_wheel_gesture_steps(ui, response.rect, 0.0, zoom_delta);
        } else {
            let direct_scroll = wheel_scrolls_page(
                self.settings.wheel_mode,
                self.fit_mode,
                self.session.spread_overflows_height,
            );
            match route_wheel_scroll(scroll_y, direct_scroll) {
                WheelScrollRoute::Ignore => {}
                WheelScrollRoute::DirectScroll(points) => {
                    self.begin_wheel_behavior(ui, WheelBehavior::DirectScroll);
                    if points.abs() >= 1.0 {
                        self.session.pan.y += points;
                    }
                }
                WheelScrollRoute::PageTurn(points) => {
                    self.apply_page_turn_wheel_steps(ui, points);
                }
            }
        }
    }
}

/// Whether the wheel moves the zoomed page instead of turning it. The zoom
/// number cannot tell: a small picture still fits the viewer at 150 %, and a
/// large photo is far taller than it at 80 %.
fn wheel_scrolls_page(
    wheel_mode: WheelMode,
    fit_mode: FitMode,
    spread_overflows_height: bool,
) -> bool {
    wheel_mode == WheelMode::ScrollWhenZoomed
        && fit_mode == FitMode::Manual
        && spread_overflows_height
}

/// Debounces a target change until the requested value has held steady for
/// `VIEW_TARGET_SETTLE_DELAY`. Returns `Some(remaining)` while the change should
/// be held (target frozen), where `remaining` is how much longer the value must
/// stay put — the caller schedules a repaint after it so the settle is not
/// missed once input stops. Returns `None` once the value has held long enough
/// and should be applied. Any different `next` restarts the timer, so a viewport
/// that keeps churning during a resize never settles until it stops moving.
fn view_target_settle_wait(
    pending: &mut Option<(u32, Instant)>,
    next: u32,
    now: Instant,
) -> Option<Duration> {
    match *pending {
        Some((pending_target, first_seen_at)) if pending_target == next => {
            let elapsed = now.duration_since(first_seen_at);
            if elapsed >= VIEW_TARGET_SETTLE_DELAY {
                *pending = None;
                None
            } else {
                Some(VIEW_TARGET_SETTLE_DELAY - elapsed)
            }
        }
        _ => {
            *pending = Some((next, now));
            Some(VIEW_TARGET_SETTLE_DELAY)
        }
    }
}

pub(in crate::app) fn target_long_edge_for_view(
    fit_mode: FitMode,
    manual_zoom: f32,
    page_viewport: Vec2,
    pixels_per_point: f32,
    original_pages: &[OriginalPageSize],
) -> u32 {
    let display_target = display_target_long_edge_for_view(
        fit_mode,
        manual_zoom,
        page_viewport,
        pixels_per_point,
        original_pages,
    );
    original_inspection_target_long_edge(fit_mode, manual_zoom, original_pages)
        .map_or(display_target, |original_target| {
            original_target.max(display_target)
        })
}

fn display_target_long_edge_for_view(
    fit_mode: FitMode,
    manual_zoom: f32,
    page_viewport: Vec2,
    pixels_per_point: f32,
    original_pages: &[OriginalPageSize],
) -> u32 {
    let base_points = match fit_mode {
        FitMode::FitWidth => page_viewport.x,
        FitMode::FitHeight => page_viewport.y,
        _ => page_viewport.x.max(page_viewport.y),
    };
    let viewport_pixels = base_points * pixels_per_point;
    let zoom_multiplier = match fit_mode {
        FitMode::Manual => manual_zoom.max(1.0),
        _ => 1.0,
    };
    let oversample = match fit_mode {
        FitMode::FitPage | FitMode::FitWidth | FitMode::FitHeight => 1.0,
        FitMode::Manual | FitMode::Original => 1.5,
    };
    let raw = viewport_pixels * oversample * zoom_multiplier;
    let exact = raw.ceil() as u32;
    let viewport_target = match fit_mode {
        FitMode::FitPage | FitMode::FitWidth | FitMode::FitHeight => clamp_target_long_edge(exact),
        FitMode::Manual | FitMode::Original => clamp_navigation_target_long_edge(exact),
    };
    fit_axis_target_long_edge(fit_mode, page_viewport, pixels_per_point, original_pages)
        .map_or(viewport_target, |axis_target| {
            viewport_target.max(axis_target)
        })
}

fn fit_axis_target_long_edge(
    fit_mode: FitMode,
    page_viewport: Vec2,
    pixels_per_point: f32,
    original_pages: &[OriginalPageSize],
) -> Option<u32> {
    let target_axis_pixels = match fit_mode {
        FitMode::FitWidth => page_viewport.x * pixels_per_point,
        FitMode::FitHeight => page_viewport.y * pixels_per_point,
        FitMode::FitPage | FitMode::Manual | FitMode::Original => return None,
    }
    .max(1.0);

    original_pages
        .iter()
        .filter_map(|size| {
            let source_axis = match fit_mode {
                FitMode::FitWidth => size.width,
                FitMode::FitHeight => size.height,
                FitMode::FitPage | FitMode::Manual | FitMode::Original => return None,
            }
            .max(1.0);
            let source_long_edge = size.long_edge().max(1.0);
            let prepared_axis = display_axis_pixels(target_axis_pixels, source_axis);
            let target = (source_long_edge * prepared_axis / source_axis).ceil() as u32;
            Some(clamp_target_long_edge(target))
        })
        .max()
}

fn display_axis_pixels(axis_pixels: f32, source_axis: f32) -> f32 {
    axis_pixels.max(1.0).ceil().min(source_axis.max(1.0))
}

fn original_inspection_target_long_edge(
    fit_mode: FitMode,
    manual_zoom: f32,
    original_pages: &[OriginalPageSize],
) -> Option<u32> {
    let needs_original_pixels = match fit_mode {
        FitMode::Original => true,
        FitMode::Manual => manual_zoom >= 1.0,
        FitMode::FitPage | FitMode::FitWidth | FitMode::FitHeight => false,
    };
    if !needs_original_pixels {
        return None;
    }
    original_pages
        .iter()
        .map(|size| clamp_target_long_edge(size.long_edge().ceil() as u32))
        .max()
}

/// Freeze/debounce state for the settle-to-exact prepared target. `applied`
/// records the view signature of the currently applied target so the update
/// point can tell resize motion (viewport changed) apart from mode switches and
/// page turns (which apply immediately). `pending` holds the debounced target
/// value and the instant it was first requested.
#[derive(Debug, Default)]
pub(in crate::app) struct ViewTargetSettle {
    applied: Option<ViewTargetSignature>,
    pending: Option<(u32, Instant)>,
    /// Viewer size in device pixels on the previous frame.
    viewer_size: Option<[u32; 2]>,
    /// Whether the viewer changed size on this frame (a live resize step).
    viewer_resized: bool,
}

impl ViewTargetSettle {
    /// Record this frame's viewer size in device pixels and return whether it
    /// changed since the previous frame.
    pub(in crate::app) fn observe_viewer_size(&mut self, size_px: [u32; 2]) -> bool {
        self.viewer_resized = self.viewer_size.is_some_and(|last| last != size_px);
        self.viewer_size = Some(size_px);
        self.viewer_resized
    }

    /// Whether the viewer is changing size on this frame. Pages drawn then skip
    /// the GPU caches keyed on display size, which would miss on every step.
    pub(in crate::app) fn viewer_resized(&self) -> bool {
        self.viewer_resized
    }
}

/// A comparable fingerprint of the inputs that drive the display target: the
/// fit/view mode and the page viewport in whole device pixels. Sub-pixel float
/// noise is rounded away so an unchanged layout compares equal frame to frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ViewTargetSignature {
    mode: (FitMode, ViewMode),
    viewport: [u32; 3],
}

impl ViewTargetSignature {
    fn new(
        fit_mode: FitMode,
        view_mode: ViewMode,
        page_viewport: Vec2,
        pixels_per_point: f32,
    ) -> Self {
        let width_px = (page_viewport.x * pixels_per_point).round().max(0.0) as u32;
        let height_px = (page_viewport.y * pixels_per_point).round().max(0.0) as u32;
        let ppp = (pixels_per_point * 1000.0).round().max(0.0) as u32;
        Self {
            mode: (fit_mode, view_mode),
            viewport: [width_px, height_px, ppp],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::app) struct OriginalPageSize {
    pub(in crate::app) width: f32,
    pub(in crate::app) height: f32,
}

impl OriginalPageSize {
    pub(in crate::app) fn long_edge(self) -> f32 {
        self.width.max(self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        target_long_edge_for_view, view_target_settle_wait, wheel_scrolls_page, OriginalPageSize,
        ViewTargetSignature, VIEW_TARGET_SETTLE_DELAY,
    };
    use super::{FitMode, ViewMode, WheelMode};
    use crate::app::commands::AppCommand;
    use crate::app::test_app::{
        click_viewer, maximizes, strip_test_app, temp_test_dir, viewer_pass, NEXT_ARROW, VIEWER,
    };
    use crate::app::{PageMetrics, SuiSuiViewApp};
    use crate::core::source::PageId;
    use egui::Vec2;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn fit_modes_can_request_viewport_native_targets_above_navigation_cap() {
        assert_eq!(
            target_long_edge_for_view(
                FitMode::FitPage,
                1.0,
                Vec2::new(10_000.0, 10_000.0),
                1.0,
                &[page_size(8192.0, 8192.0)],
            ),
            10_000
        );
    }

    #[test]
    fn fit_modes_stay_unchanged_below_navigation_cap() {
        assert_eq!(
            target_long_edge_for_view(
                FitMode::FitPage,
                1.0,
                Vec2::new(3600.0, 2100.0),
                1.0,
                &[page_size(8192.0, 8192.0)],
            ),
            3600
        );
    }

    #[test]
    fn fit_width_preserves_webtoon_source_width_when_viewport_is_wider() {
        assert_eq!(
            target_long_edge_for_view(
                FitMode::FitWidth,
                1.0,
                Vec2::new(1200.0, 1600.0),
                1.0,
                &[page_size(800.0, 20_000.0)],
            ),
            20_000
        );
    }

    #[test]
    fn fit_width_uses_display_width_for_high_resolution_webtoon() {
        assert_eq!(
            target_long_edge_for_view(
                FitMode::FitWidth,
                1.0,
                Vec2::new(1200.0, 1600.0),
                1.0,
                &[page_size(1600.0, 20_000.0)],
            ),
            15_000
        );
    }

    #[test]
    fn fit_height_uses_display_height_for_wide_panorama() {
        assert_eq!(
            target_long_edge_for_view(
                FitMode::FitHeight,
                1.0,
                Vec2::new(1600.0, 1200.0),
                1.0,
                &[page_size(20_000.0, 1600.0)],
            ),
            15_000
        );
    }

    #[test]
    fn original_mode_requests_source_long_edge_when_known() {
        assert_eq!(
            target_long_edge_for_view(
                FitMode::Original,
                1.0,
                Vec2::new(1200.0, 1600.0),
                1.0,
                &[page_size(8192.0, 8192.0)],
            ),
            8192
        );
    }

    #[test]
    fn manual_zoom_at_original_scale_requests_source_long_edge() {
        assert_eq!(
            target_long_edge_for_view(
                FitMode::Manual,
                1.1,
                Vec2::new(1200.0, 1600.0),
                1.0,
                &[page_size(8192.0, 8192.0)],
            ),
            8192
        );
    }

    #[test]
    fn original_mode_without_metrics_uses_display_target() {
        assert_eq!(
            target_long_edge_for_view(FitMode::Original, 1.0, Vec2::new(1200.0, 1600.0), 1.0, &[],),
            2400
        );
    }

    #[test]
    fn fit_target_uses_exact_display_pixels_without_quantization() {
        // A viewport that lands between the old 256px steps must resolve to its
        // exact pixel long edge (clamped to MIN 1024) rather than a rounded-up
        // multiple of 256.
        assert_eq!(
            target_long_edge_for_view(
                FitMode::FitPage,
                1.0,
                Vec2::new(1500.0, 1400.0),
                1.0,
                &[page_size(8192.0, 8192.0)],
            ),
            1500
        );
        assert_eq!(
            target_long_edge_for_view(
                FitMode::FitPage,
                1.0,
                Vec2::new(1500.4, 1400.0),
                1.0,
                &[page_size(8192.0, 8192.0)],
            ),
            1501
        );
    }

    #[test]
    fn fit_width_axis_target_uses_exact_prepared_axis() {
        // FitWidth on a source narrower than the viewport is capped at the
        // source width and scaled with a plain ceil (no 256 quantization).
        assert_eq!(
            target_long_edge_for_view(
                FitMode::FitWidth,
                1.0,
                Vec2::new(1000.0, 1600.0),
                1.0,
                &[page_size(1300.0, 5000.0)],
            ),
            // prepared axis = 1000 (< source 1300); long edge = ceil(5000 * 1000 / 1300)
            3847
        );
    }

    #[test]
    fn the_wheel_scrolls_a_zoomed_page_only_when_it_is_taller_than_the_viewer() {
        let when_zoomed = WheelMode::ScrollWhenZoomed;
        assert!(!wheel_scrolls_page(when_zoomed, FitMode::Manual, false));
        assert!(wheel_scrolls_page(when_zoomed, FitMode::Manual, true));
        assert!(!wheel_scrolls_page(when_zoomed, FitMode::FitWidth, true));
        assert!(!wheel_scrolls_page(WheelMode::PageTurn, FitMode::Manual, true));
    }

    #[test]
    fn view_target_change_waits_for_a_stable_settle_window() {
        let now = Instant::now();
        let mut pending = None;

        // First sight of the new target holds it for the full settle window.
        assert_eq!(
            view_target_settle_wait(&mut pending, 1500, now),
            Some(VIEW_TARGET_SETTLE_DELAY)
        );
        // Half way through, only the remaining time is requested.
        assert_eq!(
            view_target_settle_wait(&mut pending, 1500, now + VIEW_TARGET_SETTLE_DELAY / 2),
            Some(VIEW_TARGET_SETTLE_DELAY / 2)
        );
        // Once it has held for the whole window the change is applied.
        assert_eq!(
            view_target_settle_wait(&mut pending, 1500, now + VIEW_TARGET_SETTLE_DELAY),
            None
        );
        assert!(pending.is_none());
    }

    #[test]
    fn view_target_change_that_keeps_moving_never_settles() {
        // A resize drag produces a slightly different exact target each frame;
        // every change restarts the timer so the target stays frozen.
        let now = Instant::now();
        let mut pending = None;

        assert_eq!(
            view_target_settle_wait(&mut pending, 1500, now),
            Some(VIEW_TARGET_SETTLE_DELAY)
        );
        // A new value even after the delay restarts the full window.
        assert_eq!(
            view_target_settle_wait(&mut pending, 1512, now + VIEW_TARGET_SETTLE_DELAY),
            Some(VIEW_TARGET_SETTLE_DELAY)
        );
        // The latest value has only just been seen, so it is still held.
        assert!(view_target_settle_wait(
            &mut pending,
            1512,
            now + VIEW_TARGET_SETTLE_DELAY + VIEW_TARGET_SETTLE_DELAY / 2,
        )
        .is_some());
    }

    #[test]
    fn view_target_signature_detects_mode_and_viewport_changes() {
        let base = ViewTargetSignature::new(
            FitMode::FitPage,
            ViewMode::Single,
            Vec2::new(1000.0, 800.0),
            1.0,
        );
        // Sub-pixel noise on an otherwise identical layout compares equal.
        assert_eq!(
            base,
            ViewTargetSignature::new(
                FitMode::FitPage,
                ViewMode::Single,
                Vec2::new(1000.2, 799.8),
                1.0,
            )
        );
        // A fit-mode switch is a different signature (immediate-apply case).
        assert_ne!(
            base.mode,
            ViewTargetSignature::new(
                FitMode::FitWidth,
                ViewMode::Single,
                Vec2::new(1000.0, 800.0),
                1.0,
            )
            .mode
        );
        // A resize keeps the mode but changes the viewport fingerprint.
        let resized = ViewTargetSignature::new(
            FitMode::FitPage,
            ViewMode::Single,
            Vec2::new(1100.0, 800.0),
            1.0,
        );
        assert_eq!(base.mode, resized.mode);
        assert_ne!(base.viewport, resized.viewport);
    }

    #[test]
    fn page_arrows_ignore_clicks_while_delete_is_in_progress() {
        let dir = temp_test_dir("delete-guards-page-arrows");
        let (mut app, ctx, book_path) = strip_test_app(&dir, "arrow-guard", 5, false);
        app.view_mode = ViewMode::Single;
        app.settings.show_page_arrows = true;
        app.session.current_page = 1;
        app.set_pending_delete_job_for_test(book_path);

        // Click the right page arrow while the delete is running.
        click_viewer(&mut app, &ctx, NEXT_ARROW, 0.0, false);

        assert_eq!(app.session.current_page, 1);
        assert!(app.session.pending_page_turn.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Read from the right, the next pages lie to the left.
    #[test]
    fn page_arrows_follow_the_side_the_pages_lie_on() {
        let dir = temp_test_dir("page-arrow-mirror");
        let (mut app, ctx, _) = strip_test_app(&dir, "mirror-book", 9, false);
        app.view_mode = ViewMode::DoubleRightToLeft;
        let left_arrow = egui::pos2(42.0, NEXT_ARROW.y);
        click_viewer(&mut app, &ctx, left_arrow, 1.0, false);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(2));

        app.clear_pending_page_turns();
        app.session.current_page = 4;
        click_viewer(&mut app, &ctx, NEXT_ARROW, 3.0, false);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(2));
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_arrow_clicks_only_turn_pages() {
        let dir = temp_test_dir("page-arrow-clicks");
        let (mut app, ctx, _) = strip_test_app(&dir, "arrow-book", 9, false);
        app.view_mode = ViewMode::Single;

        // Two quick clicks are two turns, not the double-click command.
        let mut commands = click_viewer(&mut app, &ctx, NEXT_ARROW, 1.0, false);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(1));
        commands.extend(click_viewer(&mut app, &ctx, NEXT_ARROW, 1.15, false));
        assert_eq!(app.session.queued_page_turns.map(|q| q.remaining), Some(1));
        assert!(!maximizes(&commands), "{commands:?}");

        // Beside the arrow the double click still runs its command.
        app.clear_pending_page_turns();
        let middle = VIEWER.center();
        let mut commands = click_viewer(&mut app, &ctx, middle, 5.0, false);
        commands.extend(click_viewer(&mut app, &ctx, middle, 5.15, false));
        assert!(maximizes(&commands), "{commands:?}");
        assert!(app.session.pending_page_turn.is_none());

        // A dialog above the arrow takes the click.
        for time in [9.0, 10.0] {
            click_viewer(&mut app, &ctx, NEXT_ARROW, time, true);
        }
        assert!(app.session.pending_page_turn.is_none());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Between the turn and the next settled paint the page has no place yet.
    #[test]
    fn a_wheel_still_running_after_a_turn_does_not_turn_the_next_page() {
        let dir = temp_test_dir("wheel-after-turn");
        let (mut app, ctx, _) = strip_test_app(&dir, "wheel-book", 5, false);
        app.view_mode = ViewMode::Single;
        app.fit_mode = FitMode::Manual;
        app.session.manual_zoom = 3.0;
        app.settings.wheel_mode = crate::core::state::WheelMode::ScrollWhenZoomed;
        let over_page = egui::Event::PointerMoved(VIEWER.center());
        viewer_pass(&mut app, &ctx, vec![over_page], 1.0, false);
        assert!(app.session.spread_overflows_height);
        // What a page turn leaves behind.
        app.session.painted_spread = None;
        let notch = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -1.0),
            modifiers: egui::Modifiers::NONE,
        };
        viewer_pass(&mut app, &ctx, vec![notch], 1.1, false);
        assert!(app.session.pending_page_turn.is_none());
        assert_eq!(app.session.current_page, 0);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rotated_page_is_laid_out_and_decoded_as_it_lies() {
        let dir = temp_test_dir("rotated-layout");
        let (mut app, ctx, _) = strip_test_app(&dir, "rotated-book", 1, false);
        let source = app.session.source.clone().unwrap();
        let size = |width, height| PageMetrics { width, height };
        app.session
            .page_metrics
            .insert(PageId(0), size(1000.0, 1500.0));
        app.note_strip_dims_changed();
        let height =
            |app: &SuiSuiViewApp| app.strip_fallback_height(source.as_ref(), 1, 1000.0, 800.0);
        assert!((height(&app) - 1500.0).abs() < 0.1);
        app.apply_command(&ctx, AppCommand::RotateClockwise);
        assert!((height(&app) - 666.7).abs() < 0.1);
        app.apply_command(&ctx, AppCommand::RotateClockwise);
        assert!((height(&app) - 1500.0).abs() < 0.1);

        // In fit width it is the file's height that spans the window.
        app.session
            .page_metrics
            .insert(PageId(0), size(6000.0, 4000.0));
        app.note_strip_dims_changed();
        app.session.strip_visible_indices = vec![0];
        let window = egui::vec2(2560.0, 1440.0);
        for mode in [ViewMode::Single, ViewMode::VerticalStrip] {
            app.view_mode = mode;
            assert_eq!(app.target_long_edge_for(window, 1.0), 2560, "{mode:?}");
            app.apply_command(&ctx, AppCommand::RotateClockwise);
            assert_eq!(app.target_long_edge_for(window, 1.0), 3840, "{mode:?}");
            app.apply_command(&ctx, AppCommand::RotateCounterClockwise);
        }
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_decode_size_follows_the_shifted_smart_pairs() {
        let dir = temp_test_dir("smart-decode-size");
        // With a lone cover the pairs are 1-2, 3-4 and so on. The size of a
        // page is known up to `known`.
        for (page_count, known, current, expected) in [
            // The partner's size is still missing: count on a pair.
            (10, 4, 3, 2),
            // The last page of the last pair, as End leaves it.
            (5, 5, 4, 2),
            (10, 1, 0, 1),
        ] {
            let book = format!("shifted-{page_count}-{current}");
            let (mut app, _ctx, _) = strip_test_app(&dir, &book, page_count, false);
            app.view_mode = ViewMode::SmartDoubleLeftToRight;
            app.session.smart_spread_phase = 1;
            app.session.current_page = current;
            for index in 0..known {
                app.session.page_metrics.insert(
                    PageId(index),
                    PageMetrics {
                        width: 700.0,
                        height: 1000.0,
                    },
                );
            }
            assert_eq!(app.page_viewport_count_for_target(), expected, "{book}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    fn page_size(width: f32, height: f32) -> OriginalPageSize {
        OriginalPageSize { width, height }
    }
}
