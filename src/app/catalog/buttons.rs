//! What can be done with an item: reading it, and what its plugin offers.

use super::cells::ItemPainter;
use super::CatalogView;
use crate::app::ui::fonts;
use crate::app::ui::theme::{self, Accent};
use crate::core::i18n::I18n;
use crate::core::plugin::catalog::{CatalogItem, ItemButton};
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Rect, Sense};
use std::path::{Path, PathBuf};

pub(super) const HEIGHT: f32 = 40.0;
const GAP: f32 = 10.0;
const NOTICE_SECONDS: f64 = 4.0;

/// What a pressed button came to, shown for a moment.
pub(super) struct Notice {
    pub(super) button: String,
    /// The plugin's words, if it had any.
    pub(super) result: Result<Option<String>, String>,
    pub(super) until: f64,
}

impl Notice {
    pub(super) fn new(
        ctx: &egui::Context,
        button: String,
        result: Result<Option<String>, String>,
    ) -> Self {
        Self {
            button,
            result,
            until: ctx.input(|input| input.time) + NOTICE_SECONDS,
        }
    }

    fn text(&self, i18n: I18n) -> String {
        let name = ("name", self.button.clone());
        match &self.result {
            Ok(Some(message)) if !message.trim().is_empty() => message.trim().to_owned(),
            Ok(_) => i18n.with_vars("catalog.button_done", &[name]),
            Err(error) => {
                i18n.with_vars("catalog.button_failed", &[name, ("error", error.clone())])
            }
        }
    }
}

/// A plugin's button that was pressed on an item.
pub(super) struct Pressed {
    pub(super) button: ItemButton,
    pub(super) locator: String,
}

/// What was chosen while the items were drawn.
#[derive(Default)]
pub(super) struct Wanted {
    pub(super) open: Option<PathBuf>,
    pub(super) pressed: Option<Pressed>,
}

/// Draws a button and returns whether it was pressed. With `accent` it is the
/// main one.
pub(super) fn show(
    ui: &egui::Ui,
    rect: Rect,
    text: &str,
    accent: Option<Accent>,
    enabled: bool,
) -> bool {
    let sense = if enabled { Sense::CLICK } else { Sense::HOVER };
    let response = ui.interact(rect, ui.id().with(("button", text)), sense);
    let hovered = enabled && response.hovered();
    let (fill, color, font) = match accent {
        Some(accent) => {
            let lift = if hovered { 0.18 } else { 0.0 };
            let fill = accent.mark.lerp_to_gamma(Color32::WHITE, lift);
            (fill, theme::VIEWER_BG, fonts::bold(14.0))
        }
        None => {
            let strength = if hovered { 0.26 } else { 0.16 };
            let fill = Color32::WHITE.gamma_multiply(strength);
            (fill, theme::TEXT_PRIMARY, fonts::text(14.0))
        }
    };
    let color = if enabled { color } else { theme::TEXT_MUTED };
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    painter.rect_filled(rect, CornerRadius::same(8), fill);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, font, color);
    response.clicked()
}

pub(super) fn width(ui: &egui::Ui, text: &str) -> f32 {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), fonts::bold(14.0), theme::TEXT_PRIMARY);
    galley.size().x + 34.0
}

/// Where each button goes: `wide` puts reading first over the free width, the
/// others beside it, or below it where they find no room.
fn places(main: f32, others: &[f32], room: f32, wide: bool) -> (Vec<Rect>, f32) {
    let at = |x: f32, y: f32, width: f32| Rect::from_min_size(pos2(x, y), vec2(width, HEIGHT));
    let beside: f32 = others.iter().map(|width| width + GAP).sum();
    let one_line = main + beside <= room;
    let first = match (wide, one_line) {
        (true, true) => room - beside,
        (true, false) => room,
        (false, _) => main.min(room),
    };
    let mut places = vec![at(0.0, 0.0, first)];
    let (mut x, mut y) = (first + GAP, 0.0);
    for width in others {
        let width = width.min(room);
        if x + width > room + 0.5 {
            (x, y) = (0.0, y + HEIGHT + GAP);
        }
        places.push(at(x, y, width));
        x += width + GAP;
    }
    (places, y + HEIGHT)
}

impl ItemPainter<'_> {
    /// The buttons of an item in `room`, from its left side. They stand on its
    /// lower edge if `wide`, else on its upper one. Returns the height they took.
    pub(super) fn buttons(
        &mut self,
        ui: &egui::Ui,
        room: Rect,
        item: &CatalogItem,
        path: &Path,
        wide: bool,
    ) -> f32 {
        let begun = self.progress_of(path).is_some_and(|read| !read.finished());
        let read = self.look.i18n.text(if begun {
            "catalog.continue"
        } else {
            "catalog.read"
        });
        let description = self.description.clone();
        let offered = description.as_deref().map_or(&[][..], |it| &it.buttons);
        let widths: Vec<f32> = offered
            .iter()
            .map(|button| width(ui, &button.label))
            .collect();
        let (places, height) = places(width(ui, &read), &widths, room.width(), wide);
        let top = if wide {
            room.bottom() - height
        } else {
            room.top()
        };
        let origin = vec2(room.left(), top);
        if show(
            ui,
            places[0].translate(origin),
            &read,
            Some(self.accent),
            true,
        ) {
            self.wanted.open = Some(path.to_path_buf());
        }
        for (button, place) in offered.iter().zip(&places[1..]) {
            if show(ui, place.translate(origin), &button.label, None, !self.busy) {
                self.wanted.pressed = Some(Pressed {
                    button: button.clone(),
                    locator: item.locator.clone(),
                });
            }
        }
        height
    }

    /// The same, behind the right mouse button.
    pub(super) fn menu(&mut self, response: &egui::Response, item: &CatalogItem, path: &Path) {
        let description = self.description.clone();
        let offered = description.as_deref().map_or(&[][..], |it| &it.buttons);
        if offered.is_empty() {
            return;
        }
        let read = self.look.i18n.text("catalog.read");
        let (busy, wanted) = (self.busy, &mut self.wanted);
        response.context_menu(|ui| {
            if ui.button(read).clicked() {
                wanted.open = Some(path.to_path_buf());
                ui.close();
            }
            for button in offered {
                let entry = ui.add_enabled(!busy, egui::Button::new(&button.label));
                if entry.clicked() {
                    wanted.pressed = Some(Pressed {
                        button: button.clone(),
                        locator: item.locator.clone(),
                    });
                    ui.close();
                }
            }
        });
    }
}

/// What the last button came to, over the lower edge of the list.
pub(super) fn show_notice(ui: &egui::Ui, area: Rect, view: &mut CatalogView, i18n: I18n) {
    let Some(notice) = view.notice.as_ref() else {
        return;
    };
    let left = notice.until - ui.input(|input| input.time);
    if left <= 0.0 {
        view.notice = None;
        return;
    }
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_secs_f64(left));
    let room = (area.width() - 120.0).max(120.0);
    let text = notice.text(i18n);
    let galley = ui
        .painter()
        .layout(text, fonts::text(13.5), theme::TEXT_PRIMARY, room);
    let size = galley.size() + vec2(32.0, 20.0);
    let center = pos2(area.center().x, area.bottom() - 28.0 - size.y * 0.5);
    let rect = Rect::from_center_size(center, size);
    let round = CornerRadius::same(10);
    ui.painter().rect_filled(rect, round, theme::POPOVER_FILL);
    ui.painter().rect_stroke(
        rect,
        round,
        theme::subtle_stroke(),
        egui::StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.min + vec2(16.0, 10.0), galley, theme::TEXT_PRIMARY);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_share_a_line_or_wrap_below_the_main_one() {
        let (beside, height) = places(80.0, &[100.0], 320.0, true);
        assert_eq!(height, HEIGHT);
        assert_eq!((beside[0].width(), beside[1].left()), (210.0, 220.0));

        let (below, height) = places(80.0, &[150.0, 150.0, 90.0], 320.0, true);
        assert_eq!(below[0].width(), 320.0);
        assert_eq!((below[1].left(), below[1].top()), (0.0, HEIGHT + GAP));
        assert_eq!((below[2].left(), below[2].top()), (160.0, HEIGHT + GAP));
        assert_eq!(height, 3.0 * HEIGHT + 2.0 * GAP);
        for place in &below {
            assert!(place.right() <= 320.0);
        }

        let (banner, _) = places(80.0, &[100.0], 320.0, false);
        assert_eq!(banner[0].width(), 80.0);
    }
}
