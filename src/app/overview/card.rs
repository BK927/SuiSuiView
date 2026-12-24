//! The card and the pill that the overview and the book lists of plugins
//! share, so both read as one screen.

use crate::app::ui::theme;
use egui::{
    vec2, Color32, CornerRadius, FontId, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle,
};

const PADDING: f32 = 8.0;

#[derive(Clone, Copy, Default)]
pub(in crate::app) struct CardLook {
    /// The open page or book.
    pub(in crate::app) current: bool,
    /// Where the keyboard is.
    pub(in crate::app) selected: bool,
    pub(in crate::app) hovered: bool,
}

/// Paints a card with its picture and returns the picture's area and the area
/// left for text below it.
pub(in crate::app) fn paint_card(
    ui: &egui::Ui,
    rect: Rect,
    label_height: f32,
    texture: Option<&TextureHandle>,
    look: CardLook,
) -> (Rect, Rect) {
    let picture = Rect::from_min_max(rect.min, rect.max - vec2(0.0, label_height)).shrink(PADDING);
    let label = Rect::from_min_max(
        egui::pos2(rect.left() + 6.0, rect.bottom() - label_height),
        egui::pos2(rect.right() - 6.0, rect.bottom() - 2.0),
    );
    paint_frame(ui, rect, look);
    paint_picture(ui, picture, texture);
    (picture, label)
}

/// The card's ground and its outlines.
pub(in crate::app) fn paint_frame(ui: &egui::Ui, rect: Rect, look: CardLook) {
    let painter = ui.painter();
    let fill = if look.hovered {
        theme::CONTROL_FILL_HOVER
    } else {
        theme::ROW_FILL
    };
    painter.rect_filled(rect, CornerRadius::same(8), fill);
    if look.current {
        painter.rect_stroke(
            rect,
            CornerRadius::same(8),
            Stroke::new(2.0_f32, theme::ACCENT),
            StrokeKind::Inside,
        );
    }
    if look.selected {
        painter.rect_stroke(
            rect.expand(3.0),
            CornerRadius::same(10),
            Stroke::new(2.0_f32, theme::SELECT_STROKE),
            StrokeKind::Inside,
        );
    }
}

/// The whole picture inside `area`, or an empty box until there is one.
pub(in crate::app) fn paint_picture(ui: &egui::Ui, area: Rect, texture: Option<&TextureHandle>) {
    let painter = ui.painter();
    let Some(texture) = texture else {
        painter.rect_filled(area, CornerRadius::same(4), theme::INPUT_FILL);
        return;
    };
    let size = texture.size_vec2();
    let scale = (area.width() / size.x).min(area.height() / size.y);
    painter.image(
        texture.id(),
        Rect::from_center_size(area.center(), size * scale),
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// A choice in a row of choices: filled, without an outline.
pub(in crate::app) fn pill(ui: &mut egui::Ui, text: &str, height: f32, active: bool) -> Response {
    let (font, padding) = if height >= 30.0 {
        (15.0, 12.0)
    } else {
        (13.0, 10.0)
    };
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        FontId::proportional(font),
        theme::TEXT_PRIMARY,
    );
    let size = vec2(galley.size().x + padding * 2.0, height);
    let (rect, response) = ui.allocate_exact_size(size, Sense::CLICK);
    let fill = if active {
        theme::CONTROL_FILL_ACTIVE
    } else if response.hovered() {
        theme::CONTROL_FILL_HOVER
    } else {
        theme::CONTROL_FILL
    };
    let color = if ui.is_enabled() {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_MUTED
    };
    ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    ui.painter().galley_with_override_text_color(
        rect.center() - galley.size() * 0.5,
        galley,
        color,
    );
    response
}
