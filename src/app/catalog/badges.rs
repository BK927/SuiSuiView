//! The short labels a plugin puts on an item, such as "New".

use crate::app::ui::fonts;
use crate::app::ui::theme::{self, Accent};
use crate::core::plugin::catalog::Badge;
use egui::text::{LayoutJob, TextWrapping};
use egui::{pos2, vec2, Color32, CornerRadius, Pos2, Rect, TextFormat};
use std::sync::Arc;

pub(super) const HEIGHT: f32 = 20.0;
const PADDING: f32 = 7.0;
const GAP: f32 = 5.0;

/// The width of all badges side by side.
pub(super) fn width(ui: &egui::Ui, badges: &[Badge]) -> f32 {
    let each = badges
        .iter()
        .map(|badge| layout(ui, badge, f32::INFINITY).size().x + 2.0 * PADDING);
    each.sum::<f32>() + GAP * badges.len().saturating_sub(1) as f32
}

/// Paints badges from `at` to the right as far as `room` reaches. Those without
/// `highlight` stand on `ground`.
pub(super) fn paint(
    ui: &egui::Ui,
    at: Pos2,
    room: f32,
    badges: &[Badge],
    ground: Color32,
    accent: Accent,
) {
    let end = at.x + room;
    let mut x = at.x;
    for (index, badge) in badges.iter().enumerate() {
        // Only the first may be cut short; half a second one says nothing.
        let text_room = if index == 0 {
            room - 2.0 * PADDING
        } else {
            f32::INFINITY
        };
        let galley = layout(ui, badge, text_room);
        let rect =
            Rect::from_min_size(pos2(x, at.y), vec2(galley.size().x + 2.0 * PADDING, HEIGHT));
        if rect.right() > end + 0.5 {
            break;
        }
        let fill = if badge.highlight { accent.mark } else { ground };
        let round = CornerRadius::same(5);
        ui.painter().rect_filled(rect, round, fill);
        let text = rect.center() - galley.size() * 0.5;
        ui.painter().galley(text, galley, Color32::PLACEHOLDER);
        x = rect.right() + GAP;
    }
}

fn layout(ui: &egui::Ui, badge: &Badge, width: f32) -> Arc<egui::Galley> {
    let color = if badge.highlight {
        theme::VIEWER_BG
    } else {
        theme::TEXT_PRIMARY
    };
    let format = TextFormat::simple(fonts::bold(11.0), color);
    let mut job = LayoutJob::single_section(badge.label.clone(), format);
    job.wrap = TextWrapping {
        max_width: width,
        max_rows: 1,
        ..Default::default()
    };
    ui.painter().layout_job(job)
}
