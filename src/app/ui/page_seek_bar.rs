//! The page seek bar: slides in at the bottom of the viewer while the pointer
//! is there, and jumps to any page of the book.
//!
//! It is for books. A single opened image has none, although its folder is
//! what pages through it: there the app stands in for a plain picture viewer.

use super::theme;
use crate::app::{KeyboardLayer, OpenOrigin, SuiSuiViewApp, ViewMode};
use crate::core::state::ReadingDirection;
use crate::core::worker::NavigationDirection;
use egui::{self, Align2, Color32, FontId, LayerId, Order, Rect, Sense, Vec2};

const BAR_HEIGHT: f32 = 40.0;
const BAR_MARGIN: f32 = 12.0;
/// How near the bottom the pointer brings the bar up, and how far it may move
/// away before the bar leaves again.
const OPEN_ZONE: f32 = 40.0;
const KEEP_ZONE: f32 = 76.0;
const LABEL_WIDTH: f32 = 104.0;
const ANIMATION_SECONDS: f32 = 0.10;
const MIN_INTERACTIVE_ALPHA: f32 = 0.35;

impl SuiSuiViewApp {
    /// The number of pages to seek through, when the bar may show at all.
    pub(in crate::app) fn seekable_pages(&self, ctx: &egui::Context) -> Option<usize> {
        let pages = self.session.source.as_ref()?.page_count();
        (self.settings.show_page_seek_bar
            && pages > 1
            && self.session.open_origin != Some(OpenOrigin::SingleImage)
            && !self.delete_in_progress()
            && self.keyboard_layer() == KeyboardLayer::Viewer
            && !ctx.is_popup_open())
        .then_some(pages)
    }

    /// Whether the wheel is for the viewer: over it, or over the seek bar on
    /// it, which has no use for the wheel and stays while the pointer rests
    /// there.
    pub(in crate::app) fn wheel_reaches_viewer(viewer: &egui::Response) -> bool {
        let bar = LayerId::new(Order::Foreground, seek_bar_id());
        viewer.hovered()
            || viewer
                .ctx
                .pointer_hover_pos()
                .is_some_and(|pos| viewer.ctx.layer_id_at(pos) == Some(bar))
    }

    pub(in crate::app) fn show_page_seek_bar(&mut self, ctx: &egui::Context, viewer: Rect) {
        let id = seek_bar_id();
        let track_id = id.with("track");
        let was_open: bool = ctx.data(|data| data.get_temp(id)).unwrap_or(false);
        let pages = self.seekable_pages(ctx);
        let dragging = ctx.is_being_dragged(track_id);
        let (pointer, button_down) =
            ctx.input(|input| (input.pointer.hover_pos(), input.pointer.any_down()));
        let open = pages.is_some()
            && (dragging || seek_bar_wanted(viewer, pointer, button_down, was_open));
        ctx.data_mut(|data| data.insert_temp(id, open));
        let alpha = ctx.animate_bool_with_time(id.with("shown"), open, ANIMATION_SECONDS);
        let Some(pages) = pages.filter(|_| alpha > 0.001) else {
            return;
        };

        let current = self
            .session
            .pending_page_turn
            .map_or(self.session.current_page, |pending| pending.target)
            .min(pages - 1);
        // The bar follows a spread that is drawn right to left.
        let mirrored = self.view_mode != ViewMode::VerticalStrip
            && self.view_mode.reading_direction() == Some(ReadingDirection::RightToLeft);
        let size = Vec2::new((viewer.width() - BAR_MARGIN * 2.0).max(160.0), BAR_HEIGHT);
        let slide = (1.0 - alpha) * 10.0;
        let corner = egui::pos2(
            viewer.left() + BAR_MARGIN,
            viewer.bottom() - BAR_MARGIN - BAR_HEIGHT + slide,
        );
        let target = egui::Area::new(id)
            .order(Order::Foreground)
            .fixed_pos(corner)
            .interactable(open || alpha >= MIN_INTERACTIVE_ALPHA)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                // The background takes clicks beside the track, so they do not
                // reach the page below.
                let (bar, _) = ui.allocate_exact_size(size, Sense::click());
                ui.painter().rect(
                    bar,
                    8.0,
                    Color32::from_rgba_unmultiplied(18, 20, 24, 225),
                    theme::subtle_stroke(),
                    egui::StrokeKind::Inside,
                );
                let track = Rect::from_min_max(
                    egui::pos2(bar.left() + 20.0, bar.center().y - 2.0),
                    egui::pos2(bar.right() - LABEL_WIDTH, bar.center().y + 2.0),
                );
                let response = ui
                    .interact(
                        track.expand2(Vec2::new(10.0, 16.0)),
                        track_id,
                        Sense::click_and_drag(),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let picked = (response.clicked() || response.dragged() || response.drag_started())
                    .then(|| response.interact_pointer_pos())
                    .flatten()
                    .map(|pos| page_at(track, pos.x, pages, mirrored));
                let shown = picked.unwrap_or(current);
                let handle = track.left() + track.width() * fraction_of(shown, pages, mirrored);
                let read = if mirrored {
                    Rect::from_min_max(egui::pos2(handle, track.top()), track.max)
                } else {
                    Rect::from_min_max(track.min, egui::pos2(handle, track.bottom()))
                };
                ui.painter().rect_filled(track, 2.0, theme::SUBTLE_STROKE);
                ui.painter().rect_filled(read, 2.0, theme::SELECT_STROKE);
                ui.painter().circle_filled(
                    egui::pos2(handle, track.center().y),
                    if response.hovered() || response.dragged() {
                        8.0
                    } else {
                        6.0
                    },
                    theme::TEXT_PRIMARY,
                );
                // Before a click, the number says where it would go.
                let named = picked.or_else(|| {
                    response
                        .hover_pos()
                        .map(|pos| page_at(track, pos.x, pages, mirrored))
                });
                ui.painter().text(
                    egui::pos2(bar.right() - 16.0, bar.center().y),
                    Align2::RIGHT_CENTER,
                    format!("{} / {pages}", named.unwrap_or(current) + 1),
                    FontId::proportional(14.0),
                    theme::TEXT_PRIMARY,
                );
                response.widget_info(|| egui::WidgetInfo::slider(true, (shown + 1) as f64, "page"));
                picked
            })
            .inner;
        if let Some(page) = target.filter(|page| *page != current) {
            let direction = if page > current {
                NavigationDirection::Forward
            } else {
                NavigationDirection::Backward
            };
            self.jump_to_page(page, direction);
        }
    }
}

fn seek_bar_id() -> egui::Id {
    egui::Id::new("page_seek_bar")
}

/// `button_down` keeps a page being dragged across the bottom from opening it.
fn seek_bar_wanted(
    viewer: Rect,
    pointer: Option<egui::Pos2>,
    button_down: bool,
    was_open: bool,
) -> bool {
    let zone = if was_open { KEEP_ZONE } else { OPEN_ZONE };
    (was_open || !button_down)
        && pointer.is_some_and(|pos| viewer.contains(pos) && pos.y >= viewer.bottom() - zone)
}

fn page_at(track: Rect, x: f32, pages: usize, mirrored: bool) -> usize {
    let along = ((x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
    let along = if mirrored { 1.0 - along } else { along };
    let last = pages.saturating_sub(1);
    ((along * last as f32).round() as usize).min(last)
}

fn fraction_of(page: usize, pages: usize, mirrored: bool) -> f32 {
    let along = page as f32 / pages.saturating_sub(1).max(1) as f32;
    if mirrored {
        1.0 - along
    } else {
        along
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_app::{strip_test_app, temp_test_dir, viewer_pass, VIEWER};
    use std::fs;

    #[test]
    fn the_track_reaches_every_page_in_both_directions() {
        let track = Rect::from_min_size(egui::pos2(100.0, 0.0), Vec2::new(800.0, 4.0));
        for mirrored in [false, true] {
            for page in 0..58 {
                let x = track.left() + track.width() * fraction_of(page, 58, mirrored);
                assert_eq!(page_at(track, x, 58, mirrored), page);
            }
        }
        // Past either end it stays on the first or last page.
        assert_eq!(page_at(track, 0.0, 58, false), 0);
        assert_eq!(page_at(track, 5000.0, 58, false), 57);
        assert_eq!(page_at(track, 0.0, 58, true), 57);
    }

    #[test]
    fn the_bar_opens_near_the_bottom_but_not_under_a_drag() {
        let viewer = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(1000.0, 700.0));
        let at = |y| Some(egui::pos2(500.0, y));
        assert!(!seek_bar_wanted(viewer, at(500.0), false, false));
        assert!(seek_bar_wanted(viewer, at(690.0), false, false));
        assert!(!seek_bar_wanted(viewer, at(690.0), true, false));
        // Open, it leaves a little room and survives the click on it.
        assert!(seek_bar_wanted(viewer, at(640.0), true, true));
        assert!(!seek_bar_wanted(viewer, at(600.0), false, true));
        assert!(!seek_bar_wanted(viewer, None, false, true));
    }

    #[test]
    fn the_wheel_turns_pages_over_the_seek_bar_too() {
        let dir = temp_test_dir("seek-bar-wheel");
        let (mut app, ctx, _) = strip_test_app(&dir, "wheel-book", 9, false);
        app.view_mode = ViewMode::Single;
        let on_the_bar = egui::pos2(500.0, VIEWER.bottom() - 30.0);
        for (covered, start, expected) in [(false, 1.0, Some(1)), (true, 5.0, None)] {
            app.clear_pending_page_turns();
            let moved = egui::Event::PointerMoved(on_the_bar);
            viewer_pass(&mut app, &ctx, vec![moved], start, covered);
            for step in 1..4 {
                let time = start + 0.2 * f64::from(step);
                viewer_pass(&mut app, &ctx, vec![], time, covered);
            }
            let notch_down = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -1.0),
                modifiers: egui::Modifiers::NONE,
            };
            viewer_pass(&mut app, &ctx, vec![notch_down], start + 1.0, covered);
            assert_eq!(
                app.session.pending_page_turn.map(|p| p.target),
                expected,
                "covered: {covered}"
            );
        }
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_click_on_the_seek_bar_jumps_there_and_a_single_image_has_none() {
        let dir = temp_test_dir("seek-bar");
        let (mut app, ctx, _) = strip_test_app(&dir, "seek-book", 101, false);
        app.view_mode = ViewMode::Single;
        let viewer = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0));
        let mut time = 0.0;
        let mut frame = |app: &mut SuiSuiViewApp, events: Vec<egui::Event>| {
            time += 0.2;
            let input = egui::RawInput {
                screen_rect: Some(viewer),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.show_page_seek_bar(ctx, viewer));
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let click = |app: &mut SuiSuiViewApp,
                     frame: &mut dyn FnMut(&mut SuiSuiViewApp, Vec<egui::Event>),
                     x: f32| {
            let pos = egui::pos2(x, 700.0 - 12.0 - 20.0);
            frame(app, vec![egui::Event::PointerMoved(pos)]);
            frame(app, vec![]);
            frame(app, vec![button(pos, true)]);
            frame(app, vec![button(pos, false)]);
            frame(app, vec![]);
        };
        // The track runs from 32 to 884 points here.
        click(&mut app, &mut frame, 32.0 + 852.0 * 0.5);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(50));
        app.clear_pending_page_turns();
        // A right-to-left spread reads from the right end.
        app.view_mode = ViewMode::DoubleRightToLeft;
        click(&mut app, &mut frame, 32.0 + 852.0 * 0.1);
        assert_eq!(app.session.pending_page_turn.map(|p| p.target), Some(90));
        app.clear_pending_page_turns();

        app.session.open_origin = Some(OpenOrigin::SingleImage);
        click(&mut app, &mut frame, 500.0);
        assert!(app.session.pending_page_turn.is_none());
        assert_eq!(app.seekable_pages(&ctx), None);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }
}
