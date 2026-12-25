//! Covers and pages as the overview and the book lists of plugins show them,
//! so both read as one screen. The picture is the card: nothing is drawn around
//! it, and its marks follow its edges.

use crate::app::ui::theme::{self, Accent};
use egui::epaint::{RectShape, Shadow};
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    pos2, vec2, Align, Color32, CornerRadius, FontId, Rect, Response, Stroke, StrokeKind,
    TextFormat, TextureHandle, Vec2,
};

/// Height of a picture's place for a width of 1: a comic page.
pub(in crate::app) const PICTURE_RATIO: f32 = 1.43;
/// A cover that would lose more of its width than this is shown whole, so a
/// scan of front and back does not end up as a spine.
const MIN_COVER_SHOWN: f32 = 0.72;
const HOVER_SECONDS: f32 = 0.12;
const HOVER_LIFT: f32 = 3.0;
const RING_WIDTH: f32 = 2.5;

/// How a picture sits in its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum Fit {
    /// Whole, standing on the lower edge, next to its number.
    Page,
    /// Filling its place, like books on a shelf.
    Cover,
}

#[derive(Clone, Copy, Default)]
pub(in crate::app) struct CardLook {
    /// The open page or book.
    pub(in crate::app) current: bool,
    /// Where the keyboard is.
    pub(in crate::app) selected: bool,
    /// From 0 to 1 while the pointer arrives.
    pub(in crate::app) hover: f32,
    pub(in crate::app) accent: Accent,
}

/// How far the pointer's arrival on `response` has been drawn.
pub(in crate::app) fn hover(ui: &egui::Ui, response: &Response) -> f32 {
    let id = response.id.with("hover");
    ui.ctx()
        .animate_bool_with_time(id, response.hovered(), HOVER_SECONDS)
}

/// Paints a picture, or an empty place until there is one, and returns what it
/// covers.
pub(in crate::app) fn paint_picture(
    ui: &egui::Ui,
    area: Rect,
    texture: Option<&TextureHandle>,
    fit: Fit,
    round: u8,
    look: CardLook,
) -> Rect {
    let painter = ui.painter();
    let corners = CornerRadius::same(round);
    let (picture, uv) = match texture {
        Some(texture) => place(area, texture.size_vec2(), fit),
        None => (area, Rect::ZERO),
    };
    // A cover shown whole keeps the place of the others.
    let card = match fit {
        Fit::Page => picture,
        Fit::Cover => area,
    };
    let shown = lifted(card, look);
    if look.hover > 0.0 {
        let shadow = Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha((190.0 * look.hover) as u8),
        };
        painter.add(shadow.as_shape(shown, corners));
    }
    if picture != card || texture.is_none() {
        painter.rect_filled(shown, corners, theme::INPUT_FILL);
    }
    if let Some(texture) = texture {
        if picture == card {
            let image = RectShape::filled(shown, corners, Color32::WHITE);
            painter.add(image.with_texture(texture.id(), uv));
            // Dark covers would run into the ground.
            let edge = Stroke::new(1.0_f32, Color32::WHITE.gamma_multiply(0.10));
            painter.rect_stroke(shown, corners, edge, StrokeKind::Inside);
        } else {
            painter.image(texture.id(), picture, uv, Color32::WHITE);
        }
    }
    paint_rings(ui, shown, round, look);
    card
}

/// Where a card is while the pointer lifts it.
pub(in crate::app) fn lifted(card: Rect, look: CardLook) -> Rect {
    card.expand(HOVER_LIFT * look.hover)
}

/// The marks around a card: the open one, and where the keyboard is.
pub(in crate::app) fn paint_rings(ui: &egui::Ui, card: Rect, round: u8, look: CardLook) {
    let mut ring = 3.0;
    for (on, color) in [
        (look.current, theme::ACCENT_HOVER),
        (look.selected, look.accent.mark),
    ] {
        if on {
            ui.painter().rect_stroke(
                card.expand(ring),
                CornerRadius::same(round + ring as u8),
                Stroke::new(RING_WIDTH, color),
                StrokeKind::Middle,
            );
            ring += RING_WIDTH + 1.0;
        }
    }
}

/// Darkens the lower `height` of a cover, inside its round corners, so what is
/// drawn on it can be read on any picture.
pub(in crate::app) fn paint_shade(ui: &egui::Ui, cover: Rect, height: f32, round: f32) {
    let top = cover.bottom() - height;
    let mut edge = vec![pos2(cover.left(), top), pos2(cover.right(), top)];
    let quarter = std::f32::consts::FRAC_PI_2;
    for (center, start) in [
        (cover.right() - round, 0.0),
        (cover.left() + round, quarter),
    ] {
        for step in 0..=6 {
            let angle = start + quarter * step as f32 / 6.0;
            let (y, x) = angle.sin_cos();
            edge.push(pos2(center, cover.bottom() - round) + vec2(x, y) * round);
        }
    }
    // The shade grows evenly downwards, so one fan of triangles is exact.
    let mut mesh = egui::Mesh::default();
    for at in edge {
        let depth = ((at.y - top) / height).clamp(0.0, 1.0);
        mesh.colored_vertex(at, Color32::from_black_alpha((205.0 * depth) as u8));
    }
    for index in 2..mesh.vertices.len() as u32 {
        mesh.add_triangle(0, index - 1, index);
    }
    ui.painter().add(mesh);
}

/// A colour that fades across `rect`: left top, right top, left bottom and
/// right bottom.
pub(in crate::app) fn paint_fade(ui: &egui::Ui, rect: Rect, corners: [Color32; 4]) {
    let mut mesh = egui::Mesh::default();
    let at = [
        rect.left_top(),
        rect.right_top(),
        rect.left_bottom(),
        rect.right_bottom(),
    ];
    for (at, color) in at.into_iter().zip(corners) {
        mesh.colored_vertex(at, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(2, 1, 3);
    ui.painter().add(mesh);
}

/// A horizontal fade across `rect` through `(fraction, color)` stops, drawn as
/// one vertex-colored mesh with no texture.
pub(in crate::app) fn paint_horizontal_fade(ui: &egui::Ui, rect: Rect, stops: &[(f32, Color32)]) {
    let width = rect.width();
    if width <= 0.0 || rect.height() <= 0.0 || stops.len() < 2 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(stops.len() * 2);
    mesh.indices.reserve((stops.len() - 1) * 6);
    for (index, &(fraction, color)) in stops.iter().enumerate() {
        let x = rect.left() + width * fraction.clamp(0.0, 1.0);
        mesh.colored_vertex(pos2(x, rect.top()), color);
        mesh.colored_vertex(pos2(x, rect.bottom()), color);
        if index > 0 {
            let prev = ((index - 1) * 2) as u32;
            let curr = (index * 2) as u32;
            mesh.add_triangle(prev, curr, prev + 1);
            mesh.add_triangle(prev + 1, curr, curr + 1);
        }
    }
    ui.painter().add(mesh);
}

/// Fills `area` with the middle of a picture, whatever is lost at its sides.
pub(in crate::app) fn paint_backdrop(
    ui: &egui::Ui,
    area: Rect,
    texture: &TextureHandle,
    tint: Color32,
) {
    let size = texture.size_vec2();
    if size.x <= 0.0 || size.y <= 0.0 {
        return;
    }
    let scale = (area.width() / size.x).max(area.height() / size.y);
    let shown = area.size() / (size * scale);
    let uv = Rect::from_center_size(pos2(0.5, 0.5), shown);
    ui.painter().image(texture.id(), area, uv, tint);
}

/// Where a picture of `size` goes in `area`, and which part of it is shown.
fn place(area: Rect, size: Vec2, fit: Fit) -> (Rect, Rect) {
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    if size.x <= 0.0 || size.y <= 0.0 {
        return (area, whole);
    }
    let scale = (area.width() / size.x).min(area.height() / size.y);
    let fitted = size * scale;
    if fit == Fit::Page {
        let min = pos2(area.center().x - fitted.x * 0.5, area.bottom() - fitted.y);
        return (Rect::from_min_size(min, fitted), whole);
    }
    // How much of the picture's width stays when its height fills the area.
    let across = (area.width() / area.height()) / (size.x / size.y);
    if across >= 1.0 {
        // Taller than its place: titles are at the top.
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0 / across));
        return (area, uv);
    }
    if across < MIN_COVER_SHOWN {
        return (Rect::from_center_size(area.center(), fitted), whole);
    }
    let side = (1.0 - across) * 0.5;
    let uv = Rect::from_min_max(pos2(side, 0.0), pos2(1.0 - side, 1.0));
    (area, uv)
}

/// How to set a piece of text.
#[derive(Clone)]
pub(in crate::app) struct Line {
    pub(in crate::app) font: FontId,
    pub(in crate::app) color: Color32,
    /// Cut off with an ellipsis after these.
    pub(in crate::app) rows: usize,
    pub(in crate::app) align: Align,
}

/// Sets `text` at the top of `rect`, no wider than it, and returns the size it
/// took.
pub(in crate::app) fn paint_text(ui: &egui::Ui, rect: Rect, text: &str, line: Line) -> Vec2 {
    if text.is_empty() || rect.width() <= 0.0 {
        return Vec2::ZERO;
    }
    let mut format = TextFormat::simple(line.font, line.color);
    format.line_height = Some(format.font_id.size * 1.36);
    let mut job = LayoutJob::single_section(text.to_owned(), format);
    job.wrap = TextWrapping {
        max_width: rect.width(),
        max_rows: line.rows,
        ..Default::default()
    };
    job.halign = line.align;
    let x = match line.align {
        Align::Min => rect.left(),
        Align::Center => rect.center().x,
        Align::Max => rect.right(),
    };
    let galley = ui.painter().layout_job(job);
    let size = galley.size();
    ui.painter()
        .galley(pos2(x, rect.top()), galley, Color32::PLACEHOLDER);
    vec2(size.x, size.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect::from_min_size(pos2(10.0, 20.0), vec2(100.0, 143.0))
    }

    #[test]
    fn pages_are_whole_and_stand_on_the_lower_edge() {
        let (page, uv) = place(area(), vec2(200.0, 100.0), Fit::Page);
        assert_eq!(uv, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));
        assert_eq!(page.size(), vec2(100.0, 50.0));
        assert_eq!(page.bottom(), area().bottom());
    }

    #[test]
    fn covers_fill_their_place_unless_too_much_would_be_lost() {
        // A little wider than a comic page: cut at both sides.
        let (cover, uv) = place(area(), vec2(100.0, 125.0), Fit::Cover);
        assert_eq!(cover, area());
        assert!((uv.width() - 0.874).abs() < 0.001 && (uv.center().x - 0.5).abs() < 0.001);
        assert_eq!(uv.height(), 1.0);

        // A long strip: its top.
        let (cover, uv) = place(area(), vec2(100.0, 286.0), Fit::Cover);
        assert_eq!(cover, area());
        assert_eq!((uv.top(), uv.width()), (0.0, 1.0));
        assert!((uv.bottom() - 0.5).abs() < 0.001);

        // Front and back in one scan: whole.
        let (cover, uv) = place(area(), vec2(200.0, 143.0), Fit::Cover);
        assert_eq!(cover.size(), vec2(100.0, 71.5));
        assert_eq!(cover.center(), area().center());
        assert_eq!(uv.width(), 1.0);
    }
}
